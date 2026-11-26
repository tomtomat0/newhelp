package relay

import (
	"net/http"
	"os"
	"path/filepath"
)

// updateRoutes serves exactly two files from Options.UpdatesDir. Nothing else
// under /v1/update/ is registered, so every other path (including encoded
// "..") is a 404 and no name from the request ever reaches the file system.
func (s *Server) updateRoutes(mux *http.ServeMux) {
	mux.HandleFunc("GET /v1/update/manifest", s.updateFile("manifest.json", "application/json", true))
	mux.HandleFunc("GET /v1/update/helper.exe", s.updateFile("helper.exe", "application/octet-stream", false))
}

// updateFile serves the fixed file name from the update folder, opened anew
// for each request so the owner can replace it without a restart.
func (s *Server) updateFile(name, contentType string, noCache bool) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		f, err := os.Open(filepath.Join(s.opts.UpdatesDir, name))
		if err != nil {
			http.NotFound(w, r)
			return
		}
		defer f.Close()
		fi, err := f.Stat()
		if err != nil || !fi.Mode().IsRegular() {
			http.NotFound(w, r)
			return
		}
		w.Header().Set("Content-Type", contentType)
		if noCache {
			w.Header().Set("Cache-Control", "no-cache")
		}
		http.ServeContent(w, r, name, fi.ModTime(), f)
	}
}
