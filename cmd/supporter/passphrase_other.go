//go:build !windows

package main

import (
	"fmt"
	"io"
)

// readPassphrase asks for a passphrase on out and reads a line from in. The
// supporter runs on Windows; elsewhere (builds for checks) what is typed is
// shown.
func readPassphrase(prompt string, in io.Reader, out io.Writer) ([]byte, error) {
	fmt.Fprint(out, prompt)
	return readLine(in)
}
