package main

import (
	"bytes"
	"context"
	"crypto/ed25519"
	"errors"
	"fmt"
	"io"
	"os"
	"os/signal"
	"strings"
	"time"
	"unicode/utf8"

	"github.com/tomtomat0/newhelp/internal/supporter"
)

// minPassphrase is the fewest characters a key export's passphrase has.
const minPassphrase = 10

// deviceAPI is what the devices commands need of a supporter.Manager.
type deviceAPI interface {
	Devices(ctx context.Context) ([]supporter.DeviceInfo, error)
	RemoveDevice(ctx context.Context, target string) error
}

// deviceLine is the line of one PC in the list.
func deviceLine(i supporter.DeviceInfo, relayDown bool) string {
	state := "online"
	switch {
	case i.RelayOnly:
		return fmt.Sprintf("%s  relay only (no key on this PC; remove with supporter devices remove %s)  %s", i.Name, i.ID, i.ID)
	case relayDown:
		state = "state unknown"
	case !i.Registered:
		state = "not registered at the relay (set permanent access up again in a live session)"
	case !i.Online && i.LastSeen.IsZero():
		state = "offline"
	case !i.Online:
		state = "offline (last seen " + i.LastSeen.Local().Format("2006-01-02 15:04") + ")"
	}
	return fmt.Sprintf("%s  %s  %s", i.Name, state, i.ID)
}

// devicesList prints the PCs with permanent access. If the relay can't be
// asked, the PCs are listed without their state and the error is returned.
func devicesList(ctx context.Context, out io.Writer, m deviceAPI) error {
	infos, err := m.Devices(ctx)
	if infos == nil && err != nil {
		return err
	}
	if len(infos) == 0 {
		fmt.Fprintln(out, "No PCs with permanent access.")
	}
	for _, i := range infos {
		fmt.Fprintln(out, deviceLine(i, err != nil))
	}
	return err
}

// devicesRemove removes the PC whose name or ID is target, after the
// supporter says yes on in.
func devicesRemove(ctx context.Context, in io.Reader, out io.Writer, m deviceAPI, target string) error {
	infos, err := m.Devices(ctx)
	name, found := target, false
	for _, i := range infos {
		if i.ID == target || strings.EqualFold(i.Name, strings.TrimSpace(target)) {
			name, found = i.Name, true
			break
		}
	}
	if !found && err == nil {
		return fmt.Errorf("no PC with permanent access has the name or ID %q (see `supporter devices`)", target)
	}
	fmt.Fprintf(out, "Remove permanent access to %q? The PC keeps RemoteHelp installed but you can no longer connect. [y/N] ", name)
	line, _ := readLine(in)
	if a := strings.ToLower(strings.TrimSpace(string(line))); a != "y" && a != "yes" {
		fmt.Fprintln(out, "Nothing removed.")
		return nil
	}
	if err := m.RemoveDevice(ctx, target); err != nil {
		return err
	}
	fmt.Fprintf(out, "Removed %q.\n", name)
	return nil
}

// devicesCmd runs `supporter devices [remove NAME|ID]`.
func devicesCmd(args []string, in io.Reader, out io.Writer) error {
	if len(args) != 0 && !(len(args) == 2 && args[0] == "remove") {
		return errors.New("usage: supporter devices [remove NAME|ID]")
	}
	m, closeAudit, err := newManager()
	if err != nil {
		return err
	}
	defer closeAudit()
	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt)
	defer stop()
	ctx, cancel := context.WithTimeout(ctx, 30*time.Second)
	defer cancel()
	if len(args) == 2 {
		return devicesRemove(ctx, in, out, m, args[1])
	}
	return devicesList(ctx, out, m)
}

// readLine reads up to a line break from in, a byte at a time so nothing
// after it is consumed; the line break is not returned.
func readLine(in io.Reader) ([]byte, error) {
	var line []byte
	b := make([]byte, 1)
	for {
		n, err := in.Read(b)
		if n == 1 {
			if b[0] == '\n' {
				return bytes.TrimSuffix(line, []byte("\r")), nil
			}
			line = append(line, b[0])
		}
		if err != nil {
			if err == io.EOF && len(line) > 0 {
				return line, nil
			}
			return line, err
		}
	}
}

// keyCmd runs `supporter key export FILE` and `supporter key import FILE
// [--force]`.
func keyCmd(args []string, in io.Reader, out io.Writer) error {
	const use = "usage: supporter key export FILE | supporter key import FILE [--force]"
	if len(args) < 2 {
		return errors.New(use)
	}
	var files []string
	force := false
	for _, a := range args[1:] {
		if a == "--force" {
			force = true
		} else {
			files = append(files, a)
		}
	}
	if len(files) != 1 || (force && args[0] != "import") {
		return errors.New(use)
	}
	switch args[0] {
	case "export":
		return keyExport(files[0], in, out)
	case "import":
		return keyImport(files[0], force, in, out)
	}
	return errors.New(use)
}

// keyExport writes the key and the paired PCs, encrypted with a passphrase
// asked twice, to file, which must not exist yet.
func keyExport(file string, in io.Reader, out io.Writer) error {
	if _, err := os.Stat(file); err == nil {
		return fmt.Errorf("%s already exists; it is not overwritten", file)
	} else if !errors.Is(err, os.ErrNotExist) {
		return err
	}
	pass, err := readPassphrase("Passphrase for the export file (at least 10 characters): ", in, out)
	if err != nil {
		return err
	}
	if utf8.RuneCount(pass) < minPassphrase {
		return fmt.Errorf("the passphrase needs at least %d characters", minPassphrase)
	}
	again, err := readPassphrase("Repeat the passphrase: ", in, out)
	if err != nil {
		return err
	}
	if !bytes.Equal(pass, again) {
		return errors.New("the passphrases differ; nothing was written")
	}
	var buf bytes.Buffer
	if err := supporter.ExportKey(&buf, pass); err != nil {
		return err
	}
	f, err := os.OpenFile(file, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0o600)
	if err != nil {
		return err
	}
	if _, err := f.Write(buf.Bytes()); err != nil {
		f.Close()
		os.Remove(file)
		return err
	}
	if err := f.Close(); err != nil {
		os.Remove(file)
		return err
	}
	fmt.Fprintf(out, "Wrote %s. Keep it and the passphrase safe: together they give access to every paired PC.\n", file)
	return nil
}

// keyImport reads a file written by keyExport. A different key already here
// is only replaced with force (which also replaces the paired PCs).
func keyImport(file string, force bool, in io.Reader, out io.Writer) error {
	f, err := os.Open(file)
	if err != nil {
		return err
	}
	defer f.Close()
	pass, err := readPassphrase("Passphrase of the export file: ", in, out)
	if err != nil {
		return err
	}
	switch err := supporter.ImportKey(f, pass, force); {
	case errors.Is(err, supporter.ErrKeyExists):
		return errors.New("a different supporter key already exists here; --force replaces it and the paired PCs (they stay reachable only with the imported key)")
	case err != nil:
		return err
	}
	key, err := supporter.LoadOrCreateKey()
	if err != nil {
		return err
	}
	fmt.Fprintln(out, "Imported the key and the paired PCs.")
	fmt.Fprintln(out, "Supporter key fingerprint:", supporter.Fingerprint(key.Public().(ed25519.PublicKey)))
	return nil
}
