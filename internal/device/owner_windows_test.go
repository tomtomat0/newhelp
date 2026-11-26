package device

import (
	"errors"
	"path/filepath"
	"strings"
	"testing"

	"golang.org/x/sys/windows"
)

// TestSDDLOwner: the production folder and file SDDLs parse and name
// Administrators as the owner (so what the elevated helper or the service
// makes is owned by Administrators whatever the "default owner" policy
// says); the DACL-only variants tests build on set no owner.
func TestSDDLOwner(t *testing.T) {
	for name, s := range map[string]string{"DataDirSDDL": DataDirSDDL, "FileSDDL": FileSDDL, "OwnerSDDL": OwnerSDDL} {
		sd, err := windows.SecurityDescriptorFromString(s)
		if err != nil {
			t.Fatalf("%s %q: %v", name, s, err)
		}
		owner, _, err := sd.Owner()
		if err != nil || owner == nil || owner.String() != SIDAdministrators {
			t.Fatalf("%s owner = %v, %v; want Administrators", name, owner, err)
		}
	}
	if DataDirSDDL != OwnerSDDL+DataDirDACL || FileSDDL != OwnerSDDL+FileDACL {
		t.Fatal("the SDDLs are not owner + DACL")
	}
	for name, s := range map[string]string{"DataDirDACL": DataDirDACL, "FileDACL": FileDACL} {
		if strings.Contains(s, "O:") {
			t.Fatalf("%s has an owner", name)
		}
		sd, err := windows.SecurityDescriptorFromString(s)
		if err != nil {
			t.Fatalf("%s: %v", name, err)
		}
		if owner, _, _ := sd.Owner(); owner != nil {
			t.Fatalf("%s owner = %v, want none", name, owner)
		}
	}
}

// TestOwnerSetOnCreate: a folder and a file made with the production SDDLs
// are owned by Administrators, not by whoever made them. Only a token that
// may set that owner (elevated, or SYSTEM) can do it; a standard test run is
// refused with ERROR_INVALID_OWNER and skips.
func TestOwnerSetOnCreate(t *testing.T) {
	dir := filepath.Join(t.TempDir(), "RemoteHelp")
	h, err := OpenTrustedDir(dir, DataDirSDDL, true, TrustedSID)
	if errors.Is(err, windows.ERROR_INVALID_OWNER) {
		t.Skip("this token may not make Administrators the owner (not elevated)")
	}
	if err != nil {
		t.Fatalf("OpenTrustedDir with the production SDDL: %v", err)
	}
	defer windows.CloseHandle(h)
	if !OwnerTrusted(h, func(sid string) bool { return sid == SIDAdministrators }) {
		t.Fatal("the folder is not owned by Administrators")
	}
	sd, err := windows.SecurityDescriptorFromString(FileSDDL)
	if err != nil {
		t.Fatal(err)
	}
	fh, err := OpenRel(h, "f", windows.FILE_WRITE_DATA|windows.READ_CONTROL, 0, windows.FILE_CREATE, windows.FILE_NON_DIRECTORY_FILE, sd)
	if err != nil {
		t.Fatal(err)
	}
	defer windows.CloseHandle(fh)
	if !OwnerTrusted(fh, func(sid string) bool { return sid == SIDAdministrators }) {
		t.Fatal("the file is not owned by Administrators")
	}
}
