package proto

import (
	"crypto/rand"
	"errors"
	"fmt"
	"math/big"
	"strings"
)

// ErrBadCode is returned by ParseCode for input that is not an 8-digit code.
var ErrBadCode = errors.New("code must be 8 digits")

// FormatCode joins the relay channel number and the secret into the code the
// helpee reads out, e.g. "4829 1355".
func FormatCode(channel, secret string) string {
	return channel + " " + secret
}

// ParseCode splits a code typed by the supporter into channel and secret.
// Spaces and dashes are ignored; exactly 8 digits must remain.
func ParseCode(s string) (channel, secret string, err error) {
	digits := strings.Map(func(r rune) rune {
		if r == ' ' || r == '-' {
			return -1
		}
		return r
	}, strings.TrimSpace(s))
	if len(digits) != 8 {
		return "", "", ErrBadCode
	}
	for i := 0; i < len(digits); i++ {
		if digits[i] < '0' || digits[i] > '9' {
			return "", "", ErrBadCode
		}
	}
	return digits[:4], digits[4:], nil
}

// NewSecret returns 4 random decimal digits from crypto/rand.
func NewSecret() string {
	n, err := rand.Int(rand.Reader, big.NewInt(10000))
	if err != nil {
		panic("proto: crypto/rand failed: " + err.Error())
	}
	return fmt.Sprintf("%04d", n.Int64())
}
