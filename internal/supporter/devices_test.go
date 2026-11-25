package supporter

import (
	"errors"
	"os"
	"path/filepath"
	"sync"
	"testing"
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
