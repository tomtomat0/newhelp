//go:build !windows

package device

// DataDir is where the service would keep its files. (The service runs on
// Windows; this keeps the package building elsewhere.)
func DataDir() string { return "/var/lib/remotehelp" }
