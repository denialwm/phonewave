// Load the flashless SDX55M over Sahara and handle its EFS sync channel.
package main

import (
	"encoding/binary"
	"fmt"
	"log"
	"os"
	"os/exec"
	"strings"
	"syscall"
	"time"
)

func main() {
	log.SetFlags(0)
	firmware := modemPartition(read("/proc/cmdline"))
	var stat syscall.Statfs_t
	if syscall.Statfs(scratchRoot, &stat) != nil || stat.Type != 0x01021994 ||
		read("/sys/bus/pci/devices/0002:01:00.0/of_node/firmware-name") != "qcom/sdx55m/sbl1.mbn" ||
		firmware == "" {
		log.Fatal("missing SDX55M, firmware slot or runtime directory")
	}
	files, err := stageFirmware(firmware)
	if err != nil {
		log.Fatalf("modem firmware: %v", err)
	}
	synced := make(chan error, 1)
	go func() { synced <- monitorSync() }()
	if !ipcrReady() {
		go func() {
			if err := serveBoot(files); err != nil {
				log.Printf("Sahara: %v", err)
			}
		}()
		if err := loadModules(); err != nil {
			log.Fatalf("MHI: %v", err)
		}
	}
	if err := <-synced; err != nil {
		log.Fatalf("EFS sync: %v", err)
	}
}

func ipcrReady() bool {
	return len(paths("/sys/bus/pci/devices/0002:01:00.0/mhi*/mhi*_IPCR")) != 0
}

func openPort(pattern string, timeout, interval time.Duration) (*os.File, error) {
	for deadline := time.Now().Add(timeout); time.Now().Before(deadline); {
		ports := paths(pattern)
		switch len(ports) {
		case 0:
			time.Sleep(interval)
		case 1:
			return os.OpenFile(ports[0], os.O_RDWR, 0)
		default:
			return nil, fmt.Errorf("ambiguous WWAN port")
		}
	}
	return nil, fmt.Errorf("timed out waiting for WWAN port")
}

// The dedicated mission-mode sync channel is distinct from boot Sahara.
func syncReply(phase string, b []byte) (string, []byte) {
	u := binary.LittleEndian.Uint32
	if len(b) < 8 || u(b[4:]) != uint32(len(b)) {
		return "invalid", nil
	}
	switch {
	case phase == "waiting" && len(b) == 48 && u(b) == 1 && u(b[8:]) == 2 && u(b[12:]) <= 2:
		return "hello", packet(2, 48, 2, 2, 0, 2, 0, 0, 0, 0, 0, 0)
	case phase == "hello" && len(b) == 16 && u(b) == 9:
		// Send the end command only after consuming the offered entries.
		return "finishing", packet(7, 8)
	case phase == "finishing" && len(b) == 8 && u(b) == 8:
		return "waiting", nil
	}
	return "unexpected", nil
}

func monitorSync() error {
	f, err := openPort("/dev/wwan*efssync*", 3*time.Minute, 500*time.Millisecond)
	if err != nil {
		return err
	}
	defer f.Close()
	phase := "waiting"
	var b [64]byte
	for {
		n, err := f.Read(b[:])
		if err != nil {
			return err
		}
		next, reply := syncReply(phase, b[:n])
		if next == "finishing" {
			if err := discardSync(f, b[:n]); err != nil {
				clear(b[:])
				return err
			}
		}
		clear(b[:])
		phase = next
		if phase == "waiting" {
			continue
		}
		if reply == nil {
			return fmt.Errorf("%s command", phase)
		}
		if nw, err := f.Write(reply); err != nil || nw != len(reply) {
			return fmt.Errorf("could not send reply")
		}
	}
}

func loadModules() error {
	for _, name := range []string{"mhi_pci_generic", "qrtr-mhi", "mhi_wwan_ctrl", "mhi_net", "rmnet"} {
		if exec.Command("/usr/bin/modprobe", name).Run() != nil {
			return fmt.Errorf("cannot load %s", name)
		}
	}
	for i := 0; i < 300; i++ {
		if ipcrReady() {
			return nil
		}
		time.Sleep(200 * time.Millisecond)
	}
	return fmt.Errorf("timed out waiting for IPCR")
}

// EFS entries on the sync channel must be complete and non-overlapping.
func validEFS(table []byte) bool {
	if len(table) == 0 || len(table)%52 != 0 || len(table) > 3*52 {
		return false
	}
	seen := [4]bool{}
	u := binary.LittleEndian.Uint32
	for i := 0; i < len(table); i += 52 {
		e := table[i : i+52]
		name, _, _ := strings.Cut(string(e[32:]), "\x00")
		name = strings.TrimSpace(strings.ToLower(name))
		id := 0
		for j := 1; j <= 3; j++ {
			switch name {
			case fmt.Sprintf("efs%d.bin", j), fmt.Sprintf("efs%d.mbn", j), fmt.Sprintf("efs%d", j), fmt.Sprintf("mdm1m9kefs%d", j), fmt.Sprintf("m9kefs%d", j), fmt.Sprintf("m9kefs%d.bin", j):
				id = j
			}
		}
		if id == 0 || seen[id] {
			return false
		}
		seen[id] = true
		start, size := u(e[4:]), u(e[8:])
		if start == 0 || size == 0 || size > 64<<20 || start+size < start {
			return false
		}
		for j := 0; j < i; j += 52 {
			other := u(table[j+4:])
			if other < start+size && start < other+u(table[j+8:]) {
				return false
			}
		}
	}
	return true
}

func discardSync(port *os.File, offer []byte) error {
	u := binary.LittleEndian.Uint32
	start, n := u(offer[8:]), u(offer[12:])
	if start == 0 || n == 0 || n > 156 || n%52 != 0 || start+n < start {
		return fmt.Errorf("invalid table size or address")
	}
	var entries [156]byte
	defer clear(entries[:])
	if w, e := port.Write(packet(10, 16, start, n)); e != nil || w != 16 {
		return fmt.Errorf("cannot request table")
	}
	if got, e := port.Read(entries[:]); e != nil || got != int(n) {
		return fmt.Errorf("incomplete table")
	}
	if !validEFS(entries[:n]) {
		return fmt.Errorf("unexpected table entries")
	}
	var buf [32768]byte
	for i := uint32(0); i < n; i += 52 {
		off, left := u(entries[i+4:]), u(entries[i+8:])
		for left > 0 {
			count := min(uint32(len(buf)), left)
			if w, e := port.Write(packet(10, 16, off, count)); e != nil || w != 16 {
				return fmt.Errorf("cannot request data")
			}
			got, e := port.Read(buf[:])
			clear(buf[:])
			if e != nil || got != int(count) {
				return fmt.Errorf("incomplete transfer")
			}
			left -= count
			off += count
		}
	}
	return nil
}
