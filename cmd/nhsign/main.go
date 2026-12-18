// Command nhsign makes NewHelp's release key and signs and checks update
// manifests. scripts\release-key.ps1 and the GitHub workflow "Release" use it:
//
//	nhsign keygen --out DIR
//	nhsign keygen --pub FILE    (the secret key goes to stdout: pipe it on)
//	nhsign sign   --key FILE|--key-env NAME --exe FILE --version V [--product helper|supporter] [--url /v1/update/helper.exe] --out FILE
//	nhsign verify --pub BASE64 --manifest FILE [--product helper|supporter] [--exe FILE]
package main

import (
	"crypto/ed25519"
	"crypto/rand"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"errors"
	"flag"
	"fmt"
	"io"
	"io/fs"
	"os"
	"path/filepath"
	"strings"

	"github.com/tomtomat0/newhelp/internal/update"
)

func main() {
	os.Exit(run(os.Args[1:], os.Stdout, os.Stderr))
}

func run(args []string, stdout, stderr io.Writer) int {
	if len(args) == 0 {
		fmt.Fprintln(stderr, "usage: nhsign keygen|sign|verify [flags]")
		return 2
	}
	var err error
	switch args[0] {
	case "keygen":
		err = keygen(args[1:], stdout, stderr)
	case "sign":
		err = sign(args[1:], stdout, stderr)
	case "verify":
		err = verify(args[1:], stdout, stderr)
	default:
		fmt.Fprintf(stderr, "nhsign: unknown command %q (want keygen, sign or verify)\n", args[0])
		return 2
	}
	switch {
	case err == nil:
		return 0
	case errors.Is(err, flag.ErrHelp):
		return 2
	default:
		fmt.Fprintln(stderr, "nhsign:", err)
		return 1
	}
}

func newFlags(name string, stderr io.Writer) *flag.FlagSet {
	fs := flag.NewFlagSet("nhsign "+name, flag.ContinueOnError)
	fs.SetOutput(stderr)
	return fs
}

func keygen(args []string, stdout, stderr io.Writer) error {
	fl := newFlags("keygen", stderr)
	out := fl.String("out", "", "folder to write release.key and release.pub into")
	pubOut := fl.String("pub", "", "write only the public key, to this file, and the secret key to stdout")
	if err := fl.Parse(args); err != nil {
		return err
	}
	if (*out == "") == (*pubOut == "") || fl.NArg() != 0 {
		return errors.New("keygen: need --out DIR or --pub FILE")
	}
	if *pubOut != "" {
		pub, priv, err := ed25519.GenerateKey(rand.Reader)
		if err != nil {
			return err
		}
		if err := os.WriteFile(*pubOut, []byte(base64.StdEncoding.EncodeToString(pub)+"\n"), 0o644); err != nil {
			return err
		}
		_, err = fmt.Fprintln(stdout, base64.StdEncoding.EncodeToString(priv.Seed()))
		return err
	}
	keyPath := filepath.Join(*out, "release.key")
	if _, err := os.Lstat(keyPath); err == nil {
		return fmt.Errorf("%s already exists: not overwriting a release key", keyPath)
	} else if !errors.Is(err, fs.ErrNotExist) {
		return err
	}
	if err := os.MkdirAll(*out, 0o700); err != nil {
		return err
	}
	pub, priv, err := ed25519.GenerateKey(rand.Reader)
	if err != nil {
		return err
	}
	pubB64 := base64.StdEncoding.EncodeToString(pub)
	// The private key is written first and exclusively; it is the seed.
	if err := writeKeyFile(keyPath, []byte(base64.StdEncoding.EncodeToString(priv.Seed())+"\n")); err != nil {
		if errors.Is(err, fs.ErrExist) {
			return fmt.Errorf("%s already exists: not overwriting a release key", keyPath)
		}
		return fmt.Errorf("write %s: %w", keyPath, err)
	}
	pubPath := filepath.Join(*out, "release.pub")
	if err := os.WriteFile(pubPath, []byte(pubB64+"\n"), 0o644); err != nil {
		return err
	}
	fmt.Fprintf(stdout, "Wrote %s (secret: keep it offline) and %s.\nPublic key: %s\n", keyPath, pubPath, pubB64)
	return nil
}

// readKey reads a release.key file: base64 of the seed and a newline.
func readKey(path string) (ed25519.PrivateKey, error) {
	b, err := os.ReadFile(path)
	if err != nil {
		return nil, err
	}
	key, err := update.ParsePrivateKey(strings.TrimSpace(string(b)))
	if err != nil {
		return nil, fmt.Errorf("%s: not a release key file", path) // never echo the content
	}
	return key, nil
}

// envKey reads the key from the environment variable name, where a secret of
// the release workflow is.
func envKey(name string) (ed25519.PrivateKey, error) {
	key, err := update.ParsePrivateKey(strings.TrimSpace(os.Getenv(name)))
	if err != nil {
		return nil, fmt.Errorf("%s has no release key", name) // never echo the content
	}
	return key, nil
}

// hashFile returns the SHA-256 (lowercase hex) and size of the file at path.
func hashFile(path string) (string, int64, error) {
	f, err := os.Open(path)
	if err != nil {
		return "", 0, err
	}
	defer f.Close()
	h := sha256.New()
	n, err := io.Copy(h, io.LimitReader(f, update.MaxSize+1))
	if err != nil {
		return "", 0, err
	}
	if n > update.MaxSize {
		return "", 0, fmt.Errorf("%s is larger than %d bytes", path, update.MaxSize)
	}
	return hex.EncodeToString(h.Sum(nil)), n, nil
}

// productFlag adds --product to fl; the result is checked by product.
func productFlag(fl *flag.FlagSet) *string {
	return fl.String("product", "helper", "the program: helper or supporter")
}

func product(name string) (string, error) {
	switch name {
	case "helper":
		return update.Product, nil
	case "supporter":
		return update.Supporter, nil
	}
	return "", fmt.Errorf("--product must be helper or supporter, not %q", name)
}

func sign(args []string, stdout, stderr io.Writer) error {
	fl := newFlags("sign", stderr)
	keyFile := fl.String("key", "", "release.key file")
	keyEnv := fl.String("key-env", "", "environment variable with the content of release.key, instead of --key")
	exe := fl.String("exe", "", "the program to publish")
	prod := productFlag(fl)
	ver := fl.String("version", "", "its version, major.minor.patch")
	url := fl.String("url", "/v1/update/helper.exe", "where it is downloaded from")
	out := fl.String("out", "", "manifest.json to write")
	if err := fl.Parse(args); err != nil {
		return err
	}
	if (*keyFile == "") == (*keyEnv == "") || *exe == "" || *ver == "" || *out == "" || fl.NArg() != 0 {
		return errors.New("sign: need --key or --key-env, --exe, --version and --out")
	}
	p, err := product(*prod)
	if err != nil {
		return err
	}
	var key ed25519.PrivateKey
	if *keyEnv != "" {
		key, err = envKey(*keyEnv)
	} else {
		key, err = readKey(*keyFile)
	}
	if err != nil {
		return err
	}
	sum, size, err := hashFile(*exe)
	if err != nil {
		return err
	}
	m := update.Manifest{Product: p, Version: *ver, SHA256: sum, Size: size, URL: *url}
	b, err := update.Sign(m, key)
	if err != nil {
		return err
	}
	// Check our own output the way the program will.
	if _, err := update.VerifyProduct(b, key.Public().(ed25519.PublicKey), p); err != nil {
		return err
	}
	if err := os.WriteFile(*out, b, 0o644); err != nil {
		return err
	}
	fmt.Fprintf(stdout, "Signed %s version %s (%d bytes, sha256 %s) -> %s\n", filepath.Base(*exe), m.Version, m.Size, m.SHA256, *out)
	return nil
}

func verify(args []string, stdout, stderr io.Writer) error {
	fl := newFlags("verify", stderr)
	pubB64 := fl.String("pub", "", "release public key (base64)")
	manifest := fl.String("manifest", "", "manifest.json to check")
	exe := fl.String("exe", "", "also check this file's size and SHA-256")
	prod := productFlag(fl)
	if err := fl.Parse(args); err != nil {
		return err
	}
	if *pubB64 == "" || *manifest == "" || fl.NArg() != 0 {
		return errors.New("verify: need --pub and --manifest")
	}
	p, err := product(*prod)
	if err != nil {
		return err
	}
	pub, err := update.ParsePublicKey(*pubB64)
	if err != nil {
		return err
	}
	b, err := os.ReadFile(*manifest)
	if err != nil {
		return err
	}
	m, err := update.VerifyProduct(b, pub, p)
	if err != nil {
		return err
	}
	if *exe != "" {
		sum, size, err := hashFile(*exe)
		if err != nil {
			return err
		}
		if size != m.Size {
			return fmt.Errorf("%s is %d bytes, the manifest says %d", *exe, size, m.Size)
		}
		if sum != m.SHA256 {
			return fmt.Errorf("%s has sha256 %s, the manifest says %s", *exe, sum, m.SHA256)
		}
	}
	fmt.Fprintf(stdout, "OK: %s version %s, %d bytes, sha256 %s, url %s\n", m.Product, m.Version, m.Size, m.SHA256, m.URL)
	return nil
}
