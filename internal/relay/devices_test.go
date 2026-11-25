package relay

import (
	"errors"
	"path/filepath"
	"testing"
	"time"
)

func TestDevicesRoundTrip(t *testing.T) {
	path := filepath.Join(t.TempDir(), "devices.json")
	d, err := LoadDevices(path)
	if err != nil {
		t.Fatal(err)
	}
	t0 := time.Date(2026, 11, 20, 12, 0, 0, 0, time.UTC)
	a := DeviceRecord{ID: "aa", PublicKey: []byte{1, 2, 3}, Account: "Tom", Name: "Mum PC", Registered: t0}
	b := DeviceRecord{ID: "bb", PublicKey: []byte{4}, Account: "Tom", Name: "Dad PC", Registered: t0}
	c := DeviceRecord{ID: "cc", PublicKey: []byte{5}, Account: "Eve", Name: "Eve PC", Registered: t0}
	for _, r := range []DeviceRecord{a, b, c} {
		if err := d.Put(r); err != nil {
			t.Fatal(err)
		}
	}
	t1 := t0.Add(time.Hour)
	if err := d.Seen("aa", t1); err != nil {
		t.Fatal(err)
	}
	if err := d.Delete("Tom", "bb"); err != nil {
		t.Fatal(err)
	}
	if err := d.Forget("cc"); err != nil {
		t.Fatal(err)
	}
	if err := d.Delete("Tom", "bb"); !errors.Is(err, ErrNoSuchDevice) {
		t.Fatalf("second Delete = %v, want ErrNoSuchDevice", err)
	}
	if err := d.Forget("cc"); !errors.Is(err, ErrNoSuchDevice) {
		t.Fatalf("second Forget = %v, want ErrNoSuchDevice", err)
	}
	if err := d.Seen("cc", t1); err != nil {
		t.Fatalf("Seen of a removed device = %v, want nil (no-op)", err)
	}

	d2, err := LoadDevices(path)
	if err != nil {
		t.Fatal(err)
	}
	got, ok := d2.Get("aa")
	if !ok || got.Name != "Mum PC" || got.Account != "Tom" || !got.LastSeen.Equal(t1) || len(got.PublicKey) != 3 {
		t.Fatalf("reloaded record = %+v, %v", got, ok)
	}
	if _, ok := d2.Get("bb"); ok {
		t.Fatal("deleted device came back")
	}
	if _, ok := d2.Get("cc"); ok {
		t.Fatal("forgotten device came back")
	}
	if l := d2.List("Tom"); len(l) != 1 || l[0].ID != "aa" {
		t.Fatalf("List(Tom) = %+v", l)
	}
	if l := d2.List("Eve"); len(l) != 0 {
		t.Fatalf("List(Eve) = %+v", l)
	}
}

func TestDeviceDeleteOtherAccount(t *testing.T) {
	d, _ := LoadDevices(filepath.Join(t.TempDir(), "devices.json"))
	d.Put(DeviceRecord{ID: "aa", PublicKey: []byte{1}, Account: "Tom", Name: "x"})
	if err := d.Delete("Eve", "aa"); !errors.Is(err, ErrNoSuchDevice) {
		t.Fatalf("Delete by other account = %v, want ErrNoSuchDevice", err)
	}
	if _, ok := d.Get("aa"); !ok {
		t.Fatal("other account removed the device")
	}
}

func TestDevicePutTakenByOtherAccount(t *testing.T) {
	d, _ := LoadDevices(filepath.Join(t.TempDir(), "devices.json"))
	if err := d.Put(DeviceRecord{ID: "aa", PublicKey: []byte{1}, Account: "Tom", Name: "x"}); err != nil {
		t.Fatal(err)
	}
	if err := d.Put(DeviceRecord{ID: "aa", PublicKey: []byte{2}, Account: "Eve", Name: "y"}); !errors.Is(err, ErrDeviceTaken) {
		t.Fatalf("Put by other account = %v, want ErrDeviceTaken", err)
	}
	if err := d.Put(DeviceRecord{ID: "aa", PublicKey: []byte{3}, Account: "Tom", Name: "z"}); err != nil {
		t.Fatalf("same account replace: %v", err)
	}
	if r, _ := d.Get("aa"); r.Name != "z" || r.PublicKey[0] != 3 {
		t.Fatalf("not replaced: %+v", r)
	}
}
