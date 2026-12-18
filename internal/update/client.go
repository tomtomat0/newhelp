package update

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"net/http"
	"os"
	"strings"

	"github.com/tomtomat0/newhelp/internal/version"
)

// Client fetches the update manifest and file from one source: the relay
// (BaseURL) or a fixed address (ManifestURL, see GitHub).
type Client struct {
	// BaseURL is the relay's http:// or https:// URL (relay.HTTPURL maps a
	// ws:// one). A manifest url "/v1/update/NAME" is fetched from here.
	BaseURL string
	// ManifestURL, if not "", is where the manifest is, instead of on the
	// relay. Its url must then be an https:// one.
	ManifestURL string
	// HTTP is the client to use; nil means one with default settings.
	HTTP *http.Client
}

// get starts a GET for url. Redirects from https to http are refused, and
// there are at most five.
func (c Client) get(ctx context.Context, url string) (*http.Response, error) {
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, url, nil)
	if err != nil {
		return nil, err
	}
	hc := http.Client{}
	if c.HTTP != nil {
		hc = *c.HTTP // a copy, so CheckRedirect below does not change the caller's client
	}
	hc.CheckRedirect = func(r *http.Request, via []*http.Request) error {
		if len(via) >= 5 {
			return errors.New("update: too many redirects")
		}
		if via[0].URL.Scheme == "https" && r.URL.Scheme != "https" {
			return errors.New("update: redirect from https to http refused")
		}
		return nil
	}
	resp, err := hc.Do(req)
	if err != nil {
		return nil, err
	}
	if resp.StatusCode != http.StatusOK {
		resp.Body.Close()
		return nil, &statusError{resp.StatusCode, resp.Status}
	}
	return resp, nil
}

// statusError is an answer other than 200 OK.
type statusError struct {
	code   int
	status string
}

func (e *statusError) Error() string { return "update: server answered " + e.status }

func (c Client) manifestURL() string {
	if c.ManifestURL != "" {
		return c.ManifestURL
	}
	return strings.TrimSuffix(c.BaseURL, "/") + urlPrefix + "manifest"
}

// Reachable returns nil if the relay answers. One that has no update folder
// answers 404: it is up. Any other status is not the relay's own (a proxy
// that wants a sign-in, or one in front of a relay that is down).
func (c Client) Reachable(ctx context.Context) error {
	_, err := c.Manifest(ctx)
	var se *statusError
	if errors.As(err, &se) && se.code == http.StatusNotFound {
		return nil
	}
	return err
}

// Manifest returns the bytes of the manifest (on the relay, GET
// /v1/update/manifest), at most MaxManifest. It does not verify anything;
// pass the result to Verify.
func (c Client) Manifest(ctx context.Context) ([]byte, error) {
	resp, err := c.get(ctx, c.manifestURL())
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()
	b, err := io.ReadAll(io.LimitReader(resp.Body, MaxManifest+1))
	if err != nil {
		return nil, err
	}
	if len(b) > MaxManifest {
		return nil, fmt.Errorf("update: manifest is larger than %d bytes", MaxManifest)
	}
	return b, nil
}

// Download fetches m.URL into dst, which must not exist: it is created
// exclusively, so an existing file or link there is never opened. m must be
// a manifest that Verify accepted (it is checked again here: an absolute URL
// must be https). At most m.Size+1 bytes are read; the file must be exactly
// m.Size bytes with SHA-256 m.SHA256. The data is synced to disk before
// Download returns nil. On any error the partial file is removed.
func (c Client) Download(ctx context.Context, m Manifest, dst string) (err error) {
	if err := m.check(); err != nil {
		return err
	}
	url := m.URL
	if strings.HasPrefix(url, urlPrefix) {
		url = strings.TrimSuffix(c.BaseURL, "/") + url
	}
	resp, err := c.get(ctx, url)
	if err != nil {
		return err
	}
	defer resp.Body.Close()
	if resp.ContentLength > m.Size {
		return fmt.Errorf("update: file is larger than the %d bytes the manifest says", m.Size)
	}
	f, err := os.OpenFile(dst, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0o600)
	if err != nil {
		return err
	}
	defer func() {
		if err != nil {
			f.Close()
			os.Remove(dst)
		}
	}()
	h := sha256.New()
	// The cap is enforced while reading; the hash covers exactly the bytes written.
	n, err := io.Copy(io.MultiWriter(f, h), io.LimitReader(resp.Body, m.Size+1))
	if err != nil {
		return err
	}
	if n != m.Size {
		return fmt.Errorf("update: file is %d bytes (more than %d), not the %d the manifest says", n, m.Size, m.Size)
	}
	if hex.EncodeToString(h.Sum(nil)) != m.SHA256 {
		return errors.New("update: file does not match the manifest's SHA-256")
	}
	if err = f.Sync(); err != nil {
		return err
	}
	return f.Close()
}

// Decide reports whether m is worth installing: its version is strictly
// newer than current, and, if skip is a version (the one that failed the
// last time), strictly newer than skip too, so everything up to a failed
// version is skipped. A version that does not parse is never newer; a skip
// that does not parse is ignored.
func Decide(m Manifest, current version.V, skip string) (newer bool) {
	v, err := version.Parse(m.Version)
	if err != nil || !current.Less(v) {
		return false
	}
	if skip == "" {
		return true
	}
	if s, err := version.Parse(skip); err == nil && !s.Less(v) {
		return false
	}
	return true
}
