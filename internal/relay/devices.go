package relay

import (
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"slices"
	"sync"
	"time"
)

// Errors of the device registry and the device endpoints.
var (
	ErrUnknownDevice = errors.New("relay: device is not registered")
	ErrBadDeviceKey  = errors.New("relay: device key rejected")
	ErrNoSuchDevice  = errors.New("relay: unknown device")
	ErrDeviceBusy    = errors.New("relay: device already has a supporter")
	ErrDeviceOffline = errors.New("relay: device is offline or did not answer")
	ErrDeviceTaken   = errors.New("relay: device ID belongs to another account")
)

// DeviceRecord is one paired client PC as the relay knows it: only its ID,
// public key, the owning supporter account and a display name.
type DeviceRecord struct {
	ID         string    `json:"id"`
	PublicKey  []byte    `json:"public_key"`
	Account    string    `json:"account"`
	Name       string    `json:"name"`
	Registered time.Time `json:"registered"`
	LastSeen   time.Time `json:"last_seen"`
}

// Devices is the relay's registry of devices, kept in a JSON file.
type Devices struct {
	mu   sync.Mutex
	path string
	recs map[string]DeviceRecord
}

type devicesFile struct {
	Devices []DeviceRecord `json:"devices"`
}

// LoadDevices reads the registry from path. A missing file yields an empty
// registry that the first change creates.
func LoadDevices(path string) (*Devices, error) {
	d := &Devices{path: path, recs: make(map[string]DeviceRecord)}
	raw, err := os.ReadFile(path)
	if errors.Is(err, os.ErrNotExist) {
		return d, nil
	}
	if err != nil {
		return nil, err
	}
	var f devicesFile
	if err := json.Unmarshal(raw, &f); err != nil {
		return nil, fmt.Errorf("parse %s: %w", path, err)
	}
	for _, r := range f.Devices {
		d.recs[r.ID] = r
	}
	return d, nil
}

// Put adds rec, or replaces the record of the same ID if it belongs to the
// same account. It returns ErrDeviceTaken if another account owns the ID.
func (d *Devices) Put(rec DeviceRecord) error {
	d.mu.Lock()
	defer d.mu.Unlock()
	if old, ok := d.recs[rec.ID]; ok && old.Account != rec.Account {
		return ErrDeviceTaken
	}
	return d.commit(func(m map[string]DeviceRecord) { m[rec.ID] = rec })
}

// Get returns the record of id.
func (d *Devices) Get(id string) (DeviceRecord, bool) {
	d.mu.Lock()
	defer d.mu.Unlock()
	r, ok := d.recs[id]
	return r, ok
}

// List returns the devices of account, oldest registration first.
func (d *Devices) List(account string) []DeviceRecord {
	d.mu.Lock()
	defer d.mu.Unlock()
	var out []DeviceRecord
	for _, r := range d.recs {
		if r.Account == account {
			out = append(out, r)
		}
	}
	slices.SortFunc(out, func(a, b DeviceRecord) int {
		if c := a.Registered.Compare(b.Registered); c != 0 {
			return c
		}
		return compareStrings(a.ID, b.ID)
	})
	return out
}

func compareStrings(a, b string) int {
	switch {
	case a < b:
		return -1
	case a > b:
		return 1
	}
	return 0
}

// Delete removes id if it belongs to account; otherwise ErrNoSuchDevice.
func (d *Devices) Delete(account, id string) error {
	d.mu.Lock()
	defer d.mu.Unlock()
	if r, ok := d.recs[id]; !ok || r.Account != account {
		return ErrNoSuchDevice
	}
	return d.commit(func(m map[string]DeviceRecord) { delete(m, id) })
}

// Forget removes id whatever account owns it (the device itself asked).
func (d *Devices) Forget(id string) error {
	d.mu.Lock()
	defer d.mu.Unlock()
	if _, ok := d.recs[id]; !ok {
		return ErrNoSuchDevice
	}
	return d.commit(func(m map[string]DeviceRecord) { delete(m, id) })
}

// Seen records t as the last time id was connected. An unknown id is ignored
// (the device may have been removed while connected).
func (d *Devices) Seen(id string, t time.Time) error {
	d.mu.Lock()
	defer d.mu.Unlock()
	r, ok := d.recs[id]
	if !ok {
		return nil
	}
	r.LastSeen = t
	return d.commit(func(m map[string]DeviceRecord) { m[id] = r })
}

// commit applies change to a copy of the registry, saves it and, only if the
// save worked, makes it current. d.mu must be held.
func (d *Devices) commit(change func(map[string]DeviceRecord)) error {
	next := make(map[string]DeviceRecord, len(d.recs)+1)
	for k, v := range d.recs {
		next[k] = v
	}
	change(next)
	f := devicesFile{Devices: make([]DeviceRecord, 0, len(next))}
	for _, r := range next {
		f.Devices = append(f.Devices, r)
	}
	slices.SortFunc(f.Devices, func(a, b DeviceRecord) int { return compareStrings(a.ID, b.ID) })
	raw, err := json.MarshalIndent(f, "", "  ")
	if err != nil {
		return err
	}
	tmp := d.path + ".tmp"
	if err := os.WriteFile(tmp, append(raw, '\n'), 0o600); err != nil {
		return err
	}
	if err := os.Rename(tmp, d.path); err != nil {
		os.Remove(tmp)
		return err
	}
	d.recs = next
	return nil
}
