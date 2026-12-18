// Package update is NewHelp's signed automatic update: the manifest
// format, and its signing and verification with the owner's release key.
//
// Format of manifest.json, which GitHub releases have and the relay serves,
// and nhsign writes:
//
//	manifest.json = {"payload":"<base64 std of P>","sig":"<base64 std of Ed25519(releaseKey, "nh-update-v1\n" || P)>"}
//	P (UTF-8 JSON, the exact signed bytes) =
//	  {"product":"helper-windows-amd64","version":"1.4.0","sha256":"<64 lowercase hex>","size":<bytes>,"url":"/v1/update/helper.exe"}
//
// The signature covers the exact bytes P, which travel base64-encoded, so
// no JSON canonicalisation is ever needed. Verify checks the signature
// before it parses P, and then these rules: product is the wanted one; version is
// accepted by version.Parse; sha256 is 64 lowercase hex digits; size is
// 1 to MaxSize; url is "/v1/update/" and a file name of [A-Za-z0-9._-]
// (no ".." and not "."), or an https:// URL. The whole manifest is at most
// MaxManifest bytes. Unknown extra fields in P are ignored.
package update

import (
	"crypto/ed25519"
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
	"net/url"
	"strings"

	"github.com/tomtomat0/newhelp/internal/version"
)

const (
	// Product is the only product the helper installs updates for.
	Product = "helper-windows-amd64"
	// Supporter is the only product the supporter program installs.
	Supporter = "supporter-windows-amd64"
	// SigContext is put in front of the payload before it is signed, so
	// the key signs nothing else by accident.
	SigContext = "nh-update-v1\n"
	// MaxSize is the largest update file, in bytes.
	MaxSize = 32 << 20
	// MaxManifest is the largest manifest.json, in bytes.
	MaxManifest = 64 << 10

	urlPrefix = "/v1/update/"
)

// Manifest says which file is the current version of a product.
type Manifest struct {
	Product string `json:"product"`
	Version string `json:"version"`
	SHA256  string `json:"sha256"` // 64 lowercase hex digits of the file
	Size    int64  `json:"size"`   // bytes
	URL     string `json:"url"`    // "/v1/update/NAME" on the relay, or https://…
}

// ErrBadSignature means the manifest is not signed by the release key (or
// is damaged so that it cannot be checked).
var ErrBadSignature = errors.New("update: manifest signature is not valid")

type envelope struct {
	Payload string `json:"payload"`
	Sig     string `json:"sig"`
}

// Sign returns manifest.json for m, signed with key. It refuses a manifest
// Verify would refuse.
func Sign(m Manifest, key ed25519.PrivateKey) ([]byte, error) {
	if len(key) != ed25519.PrivateKeySize {
		return nil, errors.New("update: not an Ed25519 private key")
	}
	if err := m.check(); err != nil {
		return nil, err
	}
	p, err := json.Marshal(m)
	if err != nil {
		return nil, err
	}
	return seal(p, key)
}

// seal signs the exact payload p and wraps it.
func seal(p []byte, key ed25519.PrivateKey) ([]byte, error) {
	sig := ed25519.Sign(key, append([]byte(SigContext), p...))
	return json.Marshal(envelope{
		Payload: base64.StdEncoding.EncodeToString(p),
		Sig:     base64.StdEncoding.EncodeToString(sig),
	})
}

// Verify is VerifyProduct for the helper.
func Verify(b []byte, pub ed25519.PublicKey) (Manifest, error) {
	return VerifyProduct(b, pub, Product)
}

// VerifyProduct checks that b is a manifest for product signed by pub and
// follows the rules in the package comment, and returns it. Nothing in the
// payload is parsed before its signature is valid.
func VerifyProduct(b []byte, pub ed25519.PublicKey, product string) (Manifest, error) {
	if len(b) > MaxManifest {
		return Manifest{}, fmt.Errorf("update: manifest is larger than %d bytes", MaxManifest)
	}
	if len(pub) != ed25519.PublicKeySize {
		return Manifest{}, errors.New("update: not an Ed25519 public key")
	}
	var env envelope
	if err := json.Unmarshal(b, &env); err != nil {
		return Manifest{}, fmt.Errorf("update: manifest is not valid: %w", err)
	}
	p, err := base64.StdEncoding.DecodeString(env.Payload)
	if err != nil {
		return Manifest{}, ErrBadSignature
	}
	sig, err := base64.StdEncoding.DecodeString(env.Sig)
	if err != nil || len(sig) != ed25519.SignatureSize {
		return Manifest{}, ErrBadSignature
	}
	if !ed25519.Verify(pub, append([]byte(SigContext), p...), sig) {
		return Manifest{}, ErrBadSignature
	}
	var m Manifest
	if err := json.Unmarshal(p, &m); err != nil {
		return Manifest{}, fmt.Errorf("update: manifest payload is not valid: %w", err)
	}
	if m.Product != product {
		return Manifest{}, fmt.Errorf("update: manifest is for product %q, not %q", m.Product, product)
	}
	if err := m.check(); err != nil {
		return Manifest{}, err
	}
	return m, nil
}

// check applies the rules every manifest follows.
func (m Manifest) check() error {
	if m.Product != Product && m.Product != Supporter {
		return fmt.Errorf("update: unknown product %q", m.Product)
	}
	if _, err := version.Parse(m.Version); err != nil {
		return fmt.Errorf("update: manifest version %q: %w", m.Version, err)
	}
	if len(m.SHA256) != 64 {
		return errors.New("update: manifest sha256 is not 64 hex digits")
	}
	for _, c := range []byte(m.SHA256) {
		if !(c >= '0' && c <= '9' || c >= 'a' && c <= 'f') {
			return errors.New("update: manifest sha256 is not 64 lowercase hex digits")
		}
	}
	if m.Size <= 0 || m.Size > MaxSize {
		return fmt.Errorf("update: manifest size %d is not between 1 and %d", m.Size, MaxSize)
	}
	if !validURL(m.URL) {
		return fmt.Errorf("update: manifest url %q is not allowed", m.URL)
	}
	return nil
}

func validURL(s string) bool {
	if name, ok := strings.CutPrefix(s, urlPrefix); ok {
		if name == "" || name == "." || strings.Contains(name, "..") {
			return false
		}
		for _, c := range []byte(name) {
			if !(c >= 'a' && c <= 'z' || c >= 'A' && c <= 'Z' || c >= '0' && c <= '9' || c == '.' || c == '_' || c == '-') {
				return false
			}
		}
		return true
	}
	u, err := url.Parse(s)
	return err == nil && u.Scheme == "https" && u.Host != "" && u.Opaque == ""
}

// ParsePublicKey reads a base64 (standard alphabet) Ed25519 public key.
func ParsePublicKey(s string) (ed25519.PublicKey, error) {
	b, err := base64.StdEncoding.DecodeString(s)
	if err != nil || len(b) != ed25519.PublicKeySize {
		return nil, errors.New("update: public key is not 32 bytes of base64")
	}
	return ed25519.PublicKey(b), nil
}

// ParsePrivateKey reads a base64 (standard alphabet) 32-byte Ed25519 seed
// and returns the private key it makes. It does not trim anything: the
// caller removes the newline a key file ends with.
func ParsePrivateKey(s string) (ed25519.PrivateKey, error) {
	b, err := base64.StdEncoding.DecodeString(s)
	if err != nil || len(b) != ed25519.SeedSize {
		return nil, errors.New("update: private key is not 32 bytes of base64")
	}
	return ed25519.NewKeyFromSeed(b), nil
}
