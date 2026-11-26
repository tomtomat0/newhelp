package update

import (
	"crypto/ed25519"
	"crypto/rand"
	"encoding/base64"
	"encoding/json"
	"errors"
	"strings"
	"testing"
)

func newKey(t *testing.T) (ed25519.PublicKey, ed25519.PrivateKey) {
	t.Helper()
	pub, priv, err := ed25519.GenerateKey(rand.Reader)
	if err != nil {
		t.Fatal(err)
	}
	return pub, priv
}

func goodManifest() Manifest {
	return Manifest{Product: Product, Version: "1.4.0", SHA256: strings.Repeat("ab", 32), Size: 1234, URL: "/v1/update/helper.exe"}
}

// rawManifest signs the exact payload bytes p.
func rawManifest(t *testing.T, p string, priv ed25519.PrivateKey) []byte {
	t.Helper()
	b, err := seal([]byte(p), priv)
	if err != nil {
		t.Fatal(err)
	}
	return b
}

func TestSignVerify(t *testing.T) {
	pub, priv := newKey(t)
	want := goodManifest()
	b, err := Sign(want, priv)
	if err != nil {
		t.Fatal(err)
	}
	got, err := Verify(b, pub)
	if err != nil || got != want {
		t.Fatalf("Verify = %+v, %v; want %+v", got, err, want)
	}
	// The signed bytes are the documented JSON.
	var env envelope
	json.Unmarshal(b, &env)
	p, _ := base64.StdEncoding.DecodeString(env.Payload)
	wantP := `{"product":"helper-windows-amd64","version":"1.4.0","sha256":"` + want.SHA256 + `","size":1234,"url":"/v1/update/helper.exe"}`
	if string(p) != wantP {
		t.Fatalf("payload = %s\nwant %s", p, wantP)
	}
	if _, err := Sign(Manifest{}, priv); err == nil {
		t.Error("Sign accepted an empty manifest")
	}
}

func TestVerifyBadSig(t *testing.T) {
	pub, priv := newKey(t)
	otherPub, _ := newKey(t)
	good, err := Sign(goodManifest(), priv)
	if err != nil {
		t.Fatal(err)
	}
	var env envelope
	json.Unmarshal(good, &env)
	p, _ := base64.StdEncoding.DecodeString(env.Payload)
	sig, _ := base64.StdEncoding.DecodeString(env.Sig)

	enc := func(p, sig []byte) []byte {
		b, _ := json.Marshal(envelope{base64.StdEncoding.EncodeToString(p), base64.StdEncoding.EncodeToString(sig)})
		return b
	}
	flipped := append([]byte(nil), p...)
	flipped[len(flipped)/2] ^= 1
	noCtx := ed25519.Sign(priv, p) // signed without the context prefix

	cases := []struct {
		name string
		b    []byte
		pub  ed25519.PublicKey
	}{
		{"flipped payload byte", enc(flipped, sig), pub},
		{"other key", good, otherPub},
		{"no context prefix", enc(p, noCtx), pub},
		{"truncated sig", enc(p, sig[:63]), pub},
		{"empty sig", enc(p, nil), pub},
		{"bad base64 payload", []byte(`{"payload":"!!","sig":"AA=="}`), pub},
	}
	for _, c := range cases {
		if _, err := Verify(c.b, c.pub); !errors.Is(err, ErrBadSignature) {
			t.Errorf("%s: err = %v, want ErrBadSignature", c.name, err)
		}
	}
	if _, err := Verify(good, pub); err != nil {
		t.Fatal(err)
	}
}

func TestVerifyRules(t *testing.T) {
	pub, priv := newKey(t)
	hash := strings.Repeat("ab", 32)
	payload := func(product, version, sha string, size int64, url string) string {
		b, _ := json.Marshal(Manifest{product, version, sha, size, url})
		return string(b)
	}
	good := payload(Product, "1.4.0", hash, 100, "/v1/update/helper.exe")
	cases := []struct {
		name    string
		payload string
		ok      bool
	}{
		{"good", good, true},
		{"https url", payload(Product, "1.4.0", hash, 100, "https://example.com/helper.exe"), true},
		{"max size", payload(Product, "1.4.0", hash, MaxSize, "/v1/update/helper.exe"), true},
		{"unknown extra field", strings.TrimSuffix(good, "}") + `,"extra":"x"}`, true},
		{"other product", payload("helper-linux", "1.4.0", hash, 100, "/v1/update/helper.exe"), false},
		{"version 1.4", payload(Product, "1.4", hash, 100, "/v1/update/helper.exe"), false},
		{"version v1.4.0", payload(Product, "v1.4.0", hash, 100, "/v1/update/helper.exe"), false},
		{"uppercase hex", payload(Product, "1.4.0", strings.ToUpper(hash), 100, "/v1/update/helper.exe"), false},
		{"short hash", payload(Product, "1.4.0", hash[:62], 100, "/v1/update/helper.exe"), false},
		{"non-hex hash", payload(Product, "1.4.0", strings.Repeat("zz", 32), 100, "/v1/update/helper.exe"), false},
		{"size 0", payload(Product, "1.4.0", hash, 0, "/v1/update/helper.exe"), false},
		{"size negative", payload(Product, "1.4.0", hash, -1, "/v1/update/helper.exe"), false},
		{"size 32 MiB+1", payload(Product, "1.4.0", hash, MaxSize+1, "/v1/update/helper.exe"), false},
		{"http url", payload(Product, "1.4.0", hash, 100, "http://example.com/helper.exe"), false},
		{"https without host", payload(Product, "1.4.0", hash, 100, "https://"), false},
		{"dotdot url", payload(Product, "1.4.0", hash, 100, "/v1/update/../x"), false},
		{"dot url", payload(Product, "1.4.0", hash, 100, "/v1/update/."), false},
		{"other path", payload(Product, "1.4.0", hash, 100, "/other/helper.exe"), false},
		{"empty name", payload(Product, "1.4.0", hash, 100, "/v1/update/"), false},
		{"subfolder", payload(Product, "1.4.0", hash, 100, "/v1/update/a/b.exe"), false},
		{"empty url", payload(Product, "1.4.0", hash, 100, ""), false},
		{"not json", "nope", false},
	}
	for _, c := range cases {
		_, err := Verify(rawManifest(t, c.payload, priv), pub)
		if (err == nil) != c.ok {
			t.Errorf("%s: err = %v, want ok=%v", c.name, err, c.ok)
		}
		if err != nil && errors.Is(err, ErrBadSignature) {
			t.Errorf("%s: a validly signed manifest got ErrBadSignature", c.name)
		}
	}
	// Larger than MaxManifest, even though the signature is good.
	big := rawManifest(t, good[:len(good)-1]+`,"pad":"`+strings.Repeat("x", MaxManifest)+`"}`, priv)
	if _, err := Verify(big, pub); err == nil {
		t.Error("manifest over 64 KiB accepted")
	}
}

func TestParseKeys(t *testing.T) {
	pub, priv := newKey(t)
	gotPub, err := ParsePublicKey(base64.StdEncoding.EncodeToString(pub))
	if err != nil || !gotPub.Equal(pub) {
		t.Fatalf("ParsePublicKey = %v, %v", gotPub, err)
	}
	gotPriv, err := ParsePrivateKey(base64.StdEncoding.EncodeToString(priv.Seed()))
	if err != nil || !gotPriv.Equal(priv) {
		t.Fatalf("ParsePrivateKey = %v, %v", gotPriv, err)
	}
	for _, s := range []string{"", "!!!", base64.StdEncoding.EncodeToString(make([]byte, 31)), base64.StdEncoding.EncodeToString(make([]byte, 33)), base64.RawStdEncoding.EncodeToString(pub)} {
		if _, err := ParsePublicKey(s); err == nil {
			t.Errorf("ParsePublicKey(%q) accepted", s)
		}
	}
	for _, s := range []string{"", "!!!", base64.StdEncoding.EncodeToString(priv), base64.StdEncoding.EncodeToString(make([]byte, 31))} {
		if _, err := ParsePrivateKey(s); err == nil {
			t.Errorf("ParsePrivateKey(%q) accepted", s)
		}
	}
}
