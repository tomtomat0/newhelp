package supporter

import (
	"errors"
	"os"
	"path/filepath"
	"sync"
	"testing"
	"time"
)

func TestDeviceListFind(t *testing.T) {
	appdata(t)
	l, err := LoadDevices()
	if err != nil {
		t.Fatal(err)
	}
	if len(l.All()) != 0 {
		t.Fatal("not empty")
	}
	l.Put(testDevice("id1", "Mum's PC"))
	l.Put(testDevice("id2", "Office"))
	if d, err := l.Find("id2"); err != nil || d.Name != "Office" {
		t.Fatalf("by id: %+v %v", d, err)
	}
	if d, err := l.Find("mum's pc"); err != nil || d.ID != "id1" {
		t.Fatalf("by name: %+v %v", d, err)
	}
	if _, err := l.Find("nobody"); !errors.Is(err, ErrNoSuchDevice) {
		t.Fatalf("unknown: %v", err)
	}
}

func TestDeviceListNameTaken(t *testing.T) {
	appdata(t)
	l, _ := LoadDevices()
	l.Put(testDevice("id1", "Office"))
	if err := l.Put(testDevice("id2", "OFFICE")); !errors.Is(err, ErrNameTaken) {
		t.Fatalf("got %v", err)
	}
	if len(l.All()) != 1 {
		t.Fatal("the clashing device was added")
	}
	renamed := testDevice("id1", "Office 2")
	if err := l.Put(renamed); err != nil {
		t.Fatal(err)
	}
	all := l.All()
	if len(all) != 1 || all[0].Name != "Office 2" || !all[0].PublicKey.Equal(renamed.PublicKey) {
		t.Fatalf("same id was not replaced: %+v", all)
	}
}

func TestDeviceListRemove(t *testing.T) {
	appdata(t)
	l, _ := LoadDevices()
	l.Put(testDevice("id1", "A"))
	l.Put(testDevice("id2", "B"))
	if err := l.Remove("id1"); err != nil {
		t.Fatal(err)
	}
	if err := l.Remove("id1"); !errors.Is(err, ErrNoSuchDevice) {
		t.Fatalf("got %v", err)
	}
	if all := l.All(); len(all) != 1 || all[0].ID != "id2" {
		t.Fatalf("got %+v", all)
	}
}

// TestDeviceListRereads: a second list (another process) sees changes at once
// and none of them is lost; nothing but devices.json is left in the folder.
func TestDeviceListRereads(t *testing.T) {
	appdata(t)
	a, _ := LoadDevices()
	b, _ := LoadDevices()
	a.Put(testDevice("id1", "A"))
	if _, err := b.Find("id1"); err != nil {
		t.Fatalf("b does not see a's device: %v", err)
	}
	b.Put(testDevice("id2", "B"))
	if len(a.All()) != 2 {
		t.Fatalf("a does not see b's device: %+v", a.All())
	}
	var wg sync.WaitGroup
	for i := 0; i < 8; i++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			l, _ := LoadDevices()
			l.Put(testDevice(string(rune('a'+i))+"x", "P"+string(rune('a'+i))))
		}()
	}
	wg.Wait()
	if n := len(a.All()); n != 10 {
		t.Fatalf("%d devices, want 10", n)
	}
	entries, _ := os.ReadDir(filepath.Dir(DevicesPath()))
	for _, e := range entries {
		if e.Name() != "devices.json" {
			t.Errorf("leftover %s", e.Name())
		}
	}
}

func TestLoadDevicesCorrupt(t *testing.T) {
	appdata(t)
	os.MkdirAll(filepath.Dir(DevicesPath()), 0o700)
	os.WriteFile(DevicesPath(), []byte("{nope"), 0o600)
	if _, err := LoadDevices(); err == nil {
		t.Fatal("corrupt file accepted")
	}
}

func TestDeviceInfoLine(t *testing.T) {
	seen := time.Date(2026, 11, 26, 14, 2, 0, 0, time.Local)
	for _, tc := range []struct {
		d    DeviceInfo
		down bool
		want string
	}{
		{DeviceInfo{ID: "id1", Name: "Müller office", Online: true, Registered: true}, false, "Müller office  online  id1"},
		{DeviceInfo{ID: "id2", Name: "Oma", LastSeen: seen, Registered: true}, false, "Oma  offline (last seen 2026-11-26 14:02)  id2"},
		{DeviceInfo{ID: "id4", Name: "New", Registered: true}, false, "New  offline  id4"},
		{DeviceInfo{ID: "id5", Name: "Gone"}, false, "Gone  not registered at the relay (set permanent access up again in a live session)  id5"},
		{DeviceInfo{ID: "id3", Name: "Old PC", Registered: true, RelayOnly: true}, false, "Old PC  relay only (no key on this PC; remove with supporter devices remove id3)  id3"},
		{DeviceInfo{ID: "id6", Name: "A"}, true, "A  state unknown  id6"},
	} {
		if got := tc.d.Line(tc.down); got != tc.want {
			t.Errorf("Line = %q, want %q", got, tc.want)
		}
	}
}
