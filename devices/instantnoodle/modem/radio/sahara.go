package main

import (
	"encoding/binary"
	"fmt"
	"os"
	"path/filepath"
	"time"
)

// SDX55M boot image IDs from the flashless SDX55M Linux RFC.
// Static images only. Calibration comes from the modem's own partitions.
var bootFiles = map[uint32]string{
	6: "apps.mbn", 8: "qdsp6sw.mbn", 21: "sbl1.mbn", 23: "aop.mbn", 25: "tz.mbn",
	29: "acdb.mbn", 33: "hyp.mbn", 36: "multi_image_qti.mbn", 37: "multi_image.mbn",
	38: "xbl_config.elf", 40: "apdp.mbn", 41: "devcfg.mbn", 42: "sec.elf",
}

func stageBootFiles(dir string) map[uint32][]byte {
	files := make(map[uint32][]byte)
	budget := int64(256 << 20)
	for id, name := range bootFiles {
		path := filepath.Join(dir, name)
		st, err := os.Lstat(path)
		if err != nil || !st.Mode().IsRegular() || st.Size() <= 0 || st.Size() > budget {
			continue
		}
		data, err := os.ReadFile(path)
		if err == nil && int64(len(data)) == st.Size() {
			files[id] = data
			budget -= st.Size()
		}
	}
	return files
}

type bootSession struct {
	files          map[uint32][]byte
	ready, waiting bool
	active         uint32
	sent           uint64
}

func packet(words ...uint32) []byte {
	b := make([]byte, len(words)*4)
	for i, v := range words {
		binary.LittleEndian.PutUint32(b[i*4:], v)
	}
	return b
}

// A nil reply with no error ends the session. An empty reply waits for the next image.
func (s *bootSession) respond(b []byte) ([]byte, error) {
	u := binary.LittleEndian.Uint32
	if len(b) < 8 || int(u(b[4:])) != len(b) {
		return nil, fmt.Errorf("invalid command length")
	}
	switch u(b) {
	case 1:
		if len(b) != 48 || u(b[8:]) != 2 || u(b[12:]) > 2 || u(b[20:]) > 1 || s.active != 0 {
			return nil, fmt.Errorf("invalid hello")
		}
		s.ready = true
		return packet(2, 48, 2, 2, 0, u(b[20:]), 0, 0, 0, 0, 0, 0), nil
	case 3:
		if len(b) != 20 || !s.ready || s.waiting {
			return nil, fmt.Errorf("unexpected image request")
		}
		id, off, n := u(b[8:]), u(b[12:]), u(b[16:])
		if s.active != 0 && s.active != id {
			return nil, fmt.Errorf("image changed during transfer")
		}
		if _, ok := bootFiles[id]; !ok {
			if modemLabel(id) == "" || s.sent+uint64(n) > 512<<20 {
				return nil, fmt.Errorf("image %d forbidden", id)
			}
			b := readCalibration(id, off, n)
			if b == nil {
				return nil, fmt.Errorf("image %d unavailable", id)
			}
			s.active = id
			s.sent += uint64(n)
			return b, nil
		}
		data := s.files[id]
		if len(data) == 0 {
			return nil, fmt.Errorf("image %d missing", id)
		}
		end := uint64(off) + uint64(n)
		if n == 0 || end > uint64(len(data)) || s.sent+uint64(n) > 512<<20 {
			return nil, fmt.Errorf("invalid range for image %d", id)
		}
		s.active = id
		s.sent += uint64(n)
		return data[off:end], nil
	case 4:
		if len(b) != 16 || s.active == 0 || u(b[8:]) != s.active || s.waiting {
			return nil, fmt.Errorf("unexpected end of image")
		}
		if u(b[12:]) != 0 {
			return nil, fmt.Errorf("modem rejected image %d (status %d)", s.active, u(b[12:]))
		}
		s.waiting = true
		return packet(5, 8), nil
	case 6:
		if len(b) != 12 || !s.waiting || u(b[8:]) > 1 {
			return nil, fmt.Errorf("invalid completion")
		}
		s.waiting = false
		s.active = 0
		if u(b[8:]) == 1 {
			return nil, nil
		}
		return []byte{}, nil
	default:
		return nil, fmt.Errorf("unknown command %d", u(b))
	}
}

func serveBoot(files map[uint32][]byte) error {
	f, err := openPort("/dev/wwan*sahara*", 10*time.Second, 50*time.Millisecond)
	if err != nil {
		return err
	}
	defer f.Close()
	s := bootSession{files: files}
	buf := make([]byte, 512)
	for {
		n, err := f.Read(buf)
		if err != nil {
			return err
		}
		reply, err := s.respond(buf[:n])
		if err != nil {
			return err
		}
		if reply == nil {
			// Leave the channel up until the modem drops the boot interface.
			for i := 0; i < 360 && len(paths("/sys/bus/mhi/devices/*SAHARA")) > 0; i++ {
				time.Sleep(200 * time.Millisecond)
			}
			return nil
		}
		sensitive := modemLabel(s.active) != "" && !s.waiting
		for len(reply) > 0 {
			chunk := min(len(reply), 0x8000)
			n, err = f.Write(reply[:chunk])
			if sensitive {
				clear(reply[:chunk])
			}
			if err != nil || n != chunk {
				if sensitive {
					clear(reply)
				}
				return fmt.Errorf("could not send image %d", s.active)
			}
			reply = reply[n:]
		}
	}
}
