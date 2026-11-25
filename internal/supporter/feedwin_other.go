//go:build !windows

package supporter

import "context"

// RunFeedWindow does nothing on this platform, which has no feed window
// (the audit log still records every request). It returns at once.
func RunFeedWindow(ctx context.Context, m *Manager) error { return nil }
