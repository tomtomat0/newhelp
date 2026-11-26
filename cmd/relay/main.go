// Command relay runs the RemoteHelp relay and manages its supporter accounts.
//
//	relay adduser --db accounts.json --name Tom
//	relay serve --db accounts.json [--devices devices.json] [--updates DIR] --listen :8080 [--tls-cert f --tls-key f]
package main

import (
	"errors"
	"flag"
	"fmt"
	"log"
	"net/http"
	"os"
	"path/filepath"
	"time"

	"github.com/tomtomat0/newhelp/internal/relay"
)

const usage = `RemoteHelp relay

Usage:
  relay adduser --db accounts.json --name Tom
      Create a supporter account and print its token (shown only once).
  relay serve --db accounts.json --listen :8080 [--tls-cert cert.pem --tls-key key.pem]
      Run the relay. Accounts are read at start; restart after adduser.
      Permanent-access devices are kept in --devices (default: devices.json next to --db).
      --updates DIR serves DIR\manifest.json and DIR\helper.exe as the helper's signed update.
`

func main() {
	if len(os.Args) < 2 {
		fmt.Fprint(os.Stderr, usage)
		os.Exit(2)
	}
	var err error
	switch os.Args[1] {
	case "adduser":
		err = addUser(os.Args[2:])
	case "serve":
		err = serve(os.Args[2:])
	case "-h", "--help", "help":
		fmt.Print(usage)
		return
	default:
		fmt.Fprint(os.Stderr, usage)
		os.Exit(2)
	}
	if errors.Is(err, flag.ErrHelp) {
		os.Exit(2)
	}
	if err != nil {
		fmt.Fprintln(os.Stderr, "relay:", err)
		os.Exit(1)
	}
}

func addUser(args []string) error {
	fs := flag.NewFlagSet("adduser", flag.ContinueOnError)
	db := fs.String("db", "accounts.json", "accounts file")
	name := fs.String("name", "", "supporter account name")
	if err := fs.Parse(args); err != nil {
		return err
	}
	if *name == "" {
		return errors.New("adduser: --name is required")
	}
	acc, err := relay.LoadAccounts(*db)
	if err != nil {
		return err
	}
	token, err := acc.Add(*name)
	if err != nil {
		return err
	}
	fmt.Println(token)
	return nil
}

func serve(args []string) error {
	fs := flag.NewFlagSet("serve", flag.ContinueOnError)
	db := fs.String("db", "accounts.json", "accounts file")
	listen := fs.String("listen", ":8080", "listen address")
	devicesPath := fs.String("devices", "", "devices file (default devices.json beside --db)")
	updates := fs.String("updates", "", "folder with manifest.json and helper.exe to serve as the helper update")
	cert := fs.String("tls-cert", "", "TLS certificate file (enables HTTPS with --tls-key)")
	key := fs.String("tls-key", "", "TLS key file")
	if err := fs.Parse(args); err != nil {
		return err
	}
	if (*cert == "") != (*key == "") {
		return errors.New("serve: --tls-cert and --tls-key must be given together")
	}
	if *updates != "" {
		if fi, err := os.Stat(*updates); err != nil || !fi.IsDir() {
			return fmt.Errorf("serve: --updates %q is not an existing folder", *updates)
		}
	}
	acc, err := relay.LoadAccounts(*db)
	if err != nil {
		return err
	}
	if *devicesPath == "" {
		*devicesPath = filepath.Join(filepath.Dir(*db), "devices.json")
	}
	devs, err := relay.LoadDevices(*devicesPath)
	if err != nil {
		return err
	}
	srv := &http.Server{
		Addr:              *listen,
		Handler:           relay.NewServer(acc, relay.Options{Devices: devs, UpdatesDir: *updates}).Handler(),
		ReadHeaderTimeout: 10 * time.Second,
	}
	if *cert != "" {
		log.Printf("relay listening on %s (TLS)", *listen)
		return srv.ListenAndServeTLS(*cert, *key)
	}
	log.Printf("relay listening on %s", *listen)
	return srv.ListenAndServe()
}
