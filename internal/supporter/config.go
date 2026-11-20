package supporter

import (
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"runtime"
)

// Config is the supporter's saved relay account.
type Config struct {
	RelayURL string `json:"relay_url"`
	Token    string `json:"token"`
}

// ConfigPath returns where the config is kept: %APPDATA%\RemoteHelp\supporter.json
// on Windows, ~/.config/remotehelp/supporter.json elsewhere.
func ConfigPath() string {
	if runtime.GOOS == "windows" {
		dir := os.Getenv("APPDATA")
		if dir == "" {
			dir, _ = os.UserConfigDir()
		}
		return filepath.Join(dir, "RemoteHelp", "supporter.json")
	}
	home, _ := os.UserHomeDir()
	return filepath.Join(home, ".config", "remotehelp", "supporter.json")
}

// AuditPath returns where the audit log is kept: audit.log next to the config.
func AuditPath() string {
	return filepath.Join(filepath.Dir(ConfigPath()), "audit.log")
}

// LoadConfig reads the config. A missing file yields an error matching
// os.ErrNotExist.
func LoadConfig() (Config, error) {
	b, err := os.ReadFile(ConfigPath())
	if err != nil {
		return Config{}, err
	}
	var c Config
	if err := json.Unmarshal(b, &c); err != nil {
		return Config{}, fmt.Errorf("parse %s: %w", ConfigPath(), err)
	}
	return c, nil
}

// SaveConfig writes the config, readable only by the current user.
func SaveConfig(c Config) error {
	path := ConfigPath()
	dir := filepath.Dir(path)
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return err
	}
	b, err := json.MarshalIndent(c, "", "  ")
	if err != nil {
		return err
	}
	// CreateTemp makes the file 0600; renaming keeps a half-written config
	// from replacing a good one.
	f, err := os.CreateTemp(dir, "supporter-*.tmp")
	if err != nil {
		return err
	}
	_, werr := f.Write(append(b, '\n'))
	cerr := f.Close()
	if werr == nil {
		werr = cerr
	}
	if werr == nil {
		werr = os.Rename(f.Name(), path)
	}
	if werr != nil {
		os.Remove(f.Name())
	}
	return werr
}
