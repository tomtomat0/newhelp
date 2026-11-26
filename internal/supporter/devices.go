package supporter

import (
	"crypto/ed25519"
	"encoding/json"
	"errors"
	"fmt"
	"io/fs"
	"os"
	"strings"
	"sync"
	"time"
)

// Device is a PC this supporter has paired with.
type Device struct {
	ID        string            `json:"id"`
	Name      string            `json:"name"`
	PublicKey ed25519.PublicKey `json:"public_key"`
	Paired    time.Time         `json:"paired"`
}

// DeviceList is the paired devices, in devices.json (readable only by the
// current user). It holds no state: every operation reads the file again and
// every change is written through a temp file and a rename, so a second
// supporter process (the MCP server, the CLI) always sees the current list
// and a crash never leaves half a file.
type DeviceList struct{ path string }

// devicesMu keeps this process's read-modify-write cycles from interleaving.
var devicesMu sync.Mutex

type devicesFile struct {
	Devices []Device `json:"devices"`
}

// LoadDevices returns the list; a missing file is an empty list. A file that
// can't be read is an error.
func LoadDevices() (*DeviceList, error) {
	l := &DeviceList{path: DevicesPath()}
	if _, err := l.readLocked(); err != nil {
		return nil, err
	}
	return l, nil
}

func (l *DeviceList) read() ([]Device, error) {
	b, err := os.ReadFile(l.path)
	if errors.Is(err, fs.ErrNotExist) {
		return nil, nil
	}
	if err != nil {
		return nil, err
	}
	var f devicesFile
	if err := json.Unmarshal(b, &f); err != nil {
		return nil, fmt.Errorf("parse %s: %w", l.path, err)
	}
	return f.Devices, nil
}

// update reads the list, lets fn change it and writes the result.
func (l *DeviceList) update(fn func([]Device) ([]Device, error)) error {
	devicesMu.Lock()
	defer devicesMu.Unlock()
	devs, err := l.read()
	if err != nil {
		return err
	}
	if devs, err = fn(devs); err != nil {
		return err
	}
	if devs == nil {
		devs = []Device{}
	}
	b, err := json.MarshalIndent(devicesFile{Devices: devs}, "", "  ")
	if err != nil {
		return err
	}
	_, err = writeFileAtomic(l.path, append(b, '\n'), true)
	return err
}

// All returns the devices (none if the file can't be read).
func (l *DeviceList) All() []Device {
	devs, _ := l.readLocked()
	return devs
}

// Find returns the device whose ID is target, or else whose name is target
// (case-insensitively); ErrNoSuchDevice if there is none.
func (l *DeviceList) Find(target string) (Device, error) {
	devs, err := l.readLocked()
	if err != nil {
		return Device{}, err
	}
	target = strings.TrimSpace(target)
	for _, d := range devs {
		if d.ID == target {
			return d, nil
		}
	}
	for _, d := range devs {
		if strings.EqualFold(d.Name, target) {
			return d, nil
		}
	}
	return Device{}, ErrNoSuchDevice
}

// Put adds the device, or replaces the one with the same ID. Another device
// with the same name (case-insensitively) is ErrNameTaken.
func (l *DeviceList) Put(d Device) error {
	if d.ID == "" || strings.TrimSpace(d.Name) == "" {
		return errors.New("a device needs an ID and a name")
	}
	return l.update(func(devs []Device) ([]Device, error) {
		replaced := false
		for i := range devs {
			switch {
			case devs[i].ID == d.ID:
				devs[i], replaced = d, true
			case strings.EqualFold(devs[i].Name, d.Name):
				return nil, ErrNameTaken
			}
		}
		if !replaced {
			devs = append(devs, d)
		}
		return devs, nil
	})
}

// ReplaceByName adds the device in place of every device with the same name
// (case-insensitively) or the same ID: pairing a PC again under a name that
// is taken, once the supporter confirmed the replacement.
func (l *DeviceList) ReplaceByName(d Device) error {
	if d.ID == "" || strings.TrimSpace(d.Name) == "" {
		return errors.New("a device needs an ID and a name")
	}
	return l.update(func(devs []Device) ([]Device, error) {
		kept := devs[:0:0]
		for _, e := range devs {
			if e.ID != d.ID && !strings.EqualFold(e.Name, d.Name) {
				kept = append(kept, e)
			}
		}
		return append(kept, d), nil
	})
}

// Remove deletes the device with that ID; ErrNoSuchDevice if there is none.
func (l *DeviceList) Remove(id string) error {
	return l.update(func(devs []Device) ([]Device, error) {
		for i := range devs {
			if devs[i].ID == id {
				return append(devs[:i:i], devs[i+1:]...), nil
			}
		}
		return nil, ErrNoSuchDevice
	})
}

// mergeDevices adds imported devices to the list: all of them replace the
// list if replace is set, otherwise only those whose ID and name are not
// there yet are added.
func mergeDevices(in []Device, replace bool) error {
	l := &DeviceList{path: DevicesPath()}
	return l.update(func(devs []Device) ([]Device, error) {
		if replace {
			devs = nil
		}
		for _, d := range in {
			dup := false
			for _, e := range devs {
				if e.ID == d.ID || strings.EqualFold(e.Name, d.Name) {
					dup = true
					break
				}
			}
			if !dup {
				devs = append(devs, d)
			}
		}
		return devs, nil
	})
}

// readLocked is read, not while this process is replacing the file (on
// Windows a rename over a file that is being read fails).
func (l *DeviceList) readLocked() ([]Device, error) {
	devicesMu.Lock()
	defer devicesMu.Unlock()
	return l.read()
}

// List returns the devices, or the error if the file can't be read (All
// hides it). Use it where an empty result must not be taken for a real one.
func (l *DeviceList) List() ([]Device, error) { return l.readLocked() }
