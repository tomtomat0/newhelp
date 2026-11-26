package main

import (
	"errors"
	"fmt"
	"io"
	"os"

	"golang.org/x/sys/windows"
)

// readPassphrase asks for a passphrase on out and reads a line from in. If in
// is the Windows console, what is typed is not shown.
func readPassphrase(prompt string, in io.Reader, out io.Writer) ([]byte, error) {
	fmt.Fprint(out, prompt)
	f, ok := in.(*os.File)
	if !ok {
		return readLine(in)
	}
	h := windows.Handle(f.Fd())
	var mode uint32
	if windows.GetConsoleMode(h, &mode) != nil {
		return readLine(in) // not the console: a pipe or a file
	}
	if err := windows.SetConsoleMode(h, mode&^windows.ENABLE_ECHO_INPUT); err != nil {
		return nil, errors.New("could not switch off the display of what you type: " + err.Error())
	}
	defer windows.SetConsoleMode(h, mode)
	line, err := readLine(in)
	fmt.Fprintln(out)
	return line, err
}
