//go:build windows

package winui

import "testing"

// TestAppIconFallback: the test binary has no icon resources, so appIcon
// falls back to the stock icons and still returns a handle.
func TestAppIconFallback(t *testing.T) {
	if h := appIcon(1, 32); h == 0 {
		t.Error("appIcon(1, 32) = 0")
	}
	if h := appIcon(2, 16); h == 0 {
		t.Error("appIcon(2, 16) = 0")
	}
}
