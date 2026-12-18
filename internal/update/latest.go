package update

import (
	"context"
	"crypto/ed25519"
	"errors"
	"fmt"
	"sort"

	"github.com/tomtomat0/newhelp/internal/version"
)

// githubLatest is where the newest GitHub release's files are. GitHub leaves
// drafts and pre-releases out of "latest", so a pre-release updates nobody.
const githubLatest = "https://github.com/tomtomat0/newhelp/releases/latest/download/"

// GitHub is the client for the newest GitHub release of product. The file it
// names is the manifest the workflow .github/workflows/release.yml uploads.
func GitHub(product string) Client {
	return Client{ManifestURL: githubLatest + ManifestName(product)}
}

// ManifestName is the file name of product's manifest in a GitHub release.
func ManifestName(product string) string {
	if product == Supporter {
		return "supporter-manifest.json"
	}
	return "helper-manifest.json"
}

// Found is a valid manifest and the client it came from, which also
// downloads its file.
type Found struct {
	Manifest
	From Client
}

// Latest asks every client for product's manifest and returns those signed
// by pub, newest version first (for the same version, in the clients'
// order). One source that does not answer, or has no manifest, is normal as
// long as another has one; a manifest with a bad signature is always passed
// to logf. Only if there is no valid manifest at all is it an error.
func Latest(ctx context.Context, clients []Client, pub ed25519.PublicKey, product string, logf func(string, ...any)) ([]Found, error) {
	var found []Found
	var errs []error
	for _, c := range clients {
		m, err := c.latest(ctx, pub, product)
		if err != nil {
			errs = append(errs, err)
			if errors.Is(err, ErrBadSignature) && logf != nil {
				logf("update: %s: %v", c.manifestURL(), err)
			}
			continue
		}
		found = append(found, Found{m, c})
	}
	if len(found) == 0 {
		return nil, errors.Join(errs...)
	}
	sort.SliceStable(found, func(i, j int) bool {
		// check has parsed both versions.
		a, _ := version.Parse(found[i].Version)
		b, _ := version.Parse(found[j].Version)
		return b.Less(a)
	})
	return found, nil
}

func (c Client) latest(ctx context.Context, pub ed25519.PublicKey, product string) (Manifest, error) {
	ctx, cancel := context.WithTimeout(ctx, manifestTimeout)
	defer cancel()
	b, err := c.Manifest(ctx)
	if err != nil {
		return Manifest{}, err
	}
	return VerifyProduct(b, pub, product)
}

// downloadAny puts the newest found version's file at dst, from the first
// source with that version that delivers it.
func downloadAny(ctx context.Context, found []Found, dst string) (Manifest, error) {
	var errs []error
	for _, f := range found {
		if f.Version != found[0].Version {
			break // an older version is not a fallback
		}
		dctx, cancel := context.WithTimeout(ctx, downloadTimeout)
		err := f.From.Download(dctx, f.Manifest, dst)
		cancel()
		if err == nil {
			return f.Manifest, nil
		}
		errs = append(errs, fmt.Errorf("download %s: %w", f.Version, err))
	}
	return Manifest{}, errors.Join(errs...)
}
