package main

import (
	"fmt"
	"io/fs"
	"os"
	"path/filepath"
	"strings"
	"syscall"
	"time"
)

const scratchRoot = "/run/sdx55m"

// The modem partition follows the slot selected by the bootloader.
func modemPartition(cmd string) string {
	var name string
	for _, arg := range strings.Fields(cmd) {
		suffix, ok := strings.CutPrefix(arg, "androidboot.slot_suffix=")
		if !ok {
			continue
		}
		if name != "" || (suffix != "_a" && suffix != "_b") {
			return ""
		}
		name = "modem" + suffix
	}
	return name
}

func partition(label string) (string, error) {
	var dev string
	for _, file := range paths("/sys/class/block/sd*/uevent") {
		attrs := "\n" + read(file) + "\n"
		if !strings.Contains(attrs, "\nPARTNAME="+label+"\n") || !strings.Contains(attrs, "\nDEVTYPE=partition\n") {
			continue
		}
		if dev != "" {
			return "", fmt.Errorf("ambiguous partition")
		}
		dev = "/dev/" + filepath.Base(filepath.Dir(file))
	}
	return dev, nil
}

func stageFirmware(name string) (map[uint32][]byte, error) {
	var dev string
	for i := 0; i < 40; i++ {
		var err error
		dev, err = partition(name)
		if err != nil {
			return nil, err
		}
		if dev != "" {
			break
		}
		time.Sleep(150 * time.Millisecond)
	}
	if dev == "" {
		return nil, fmt.Errorf("%s unavailable", name)
	}
	dir := scratchRoot + "/modem-ro"
	if err := os.Mkdir(dir, 0700); err != nil {
		return nil, err
	}
	if err := syscall.Mount(dev, dir, "vfat", syscall.MS_RDONLY|syscall.MS_NODEV|syscall.MS_NOSUID|syscall.MS_NOEXEC, ""); err != nil {
		return nil, err
	}
	files := stageBootFiles(dir + "/image/sdx55m")
	profiles := scratchRoot + "/firmware/modem_pr"
	ready := validBoot(files[21]) && copyProfiles(dir+"/image/modem_pr", profiles)
	if err := syscall.Unmount(dir, 0); err != nil {
		return nil, err
	}
	if !ready {
		return nil, fmt.Errorf("invalid boot image or missing modem profiles")
	}
	// Firmware requests both spellings on the original FAT filesystem.
	if err := os.Symlink("so", profiles+"/SO"); err != nil && !os.IsExist(err) {
		return nil, err
	}
	if err := os.WriteFile(scratchRoot+"/sbl1.mbn", files[21], 0600); err != nil {
		return nil, err
	}
	return files, nil
}

func validBoot(b []byte) bool {
	return len(b) == 547904 && string(b[:4]) == "\x7fELF" && (b[4] == 1 || b[4] == 2) && b[5] == 1
}

func read(path string) string {
	b, _ := os.ReadFile(path)
	return strings.TrimRight(string(b), "\x00\r\n")
}

func paths(pattern string) []string { names, _ := filepath.Glob(pattern); return names }

func modemLabel(id uint32) string {
	switch id {
	case 34:
		return "mdmddr"
	case 16:
		return "mdm1m9kefs1"
	case 17:
		return "mdm1m9kefs2"
	case 20:
		return "mdm1m9kefs3"
	}
	return ""
}

func readCalibration(id, off, n uint32) []byte {
	label := modemLabel(id)
	if label == "" || n == 0 || n > 16<<20 || modemPartition(read("/proc/cmdline")) == "" {
		return nil
	}
	dev, err := partition(label)
	if err != nil || dev == "" {
		return nil
	}
	f, err := os.Open(dev)
	if err != nil {
		return nil
	}
	defer f.Close()
	size, err := f.Seek(0, 2)
	if err != nil || size <= 0 || size > 128<<20 || int64(off)+int64(n) > size {
		return nil
	}
	buf := make([]byte, n)
	if got, err := f.ReadAt(buf, int64(off)); err != nil || got != len(buf) {
		clear(buf)
		return nil
	}
	return buf
}

func copyProfiles(src, dst string) bool {
	tree := os.DirFS(src)
	budget := int64(128 << 20)
	entries := 0
	err := fs.WalkDir(tree, ".", func(path string, entry fs.DirEntry, err error) error {
		if err != nil {
			return err
		}
		entries++
		if entries > 12000 || entry.Type()&os.ModeSymlink != 0 {
			return fs.ErrInvalid
		}
		if entry.IsDir() {
			return nil
		}
		info, err := entry.Info()
		if err != nil || !info.Mode().IsRegular() || info.Size() > budget {
			return fs.ErrInvalid
		}
		budget -= info.Size()
		return nil
	})
	if err != nil || entries <= 1 {
		return false
	}
	return os.CopyFS(dst, tree) == nil
}
