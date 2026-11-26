//go:build !windows

package supporter

import (
	"bufio"
	"context"
	"fmt"
	"os"
	"strings"

	"github.com/tomtomat0/newhelp/internal/proto"
)

var _ Approver = DialogApprover{}

// DialogApprover asks the human supporter on the terminal (/dev/tty), so it
// works even when stdin and stdout carry the MCP protocol. ctx is only
// checked before asking.
type DialogApprover struct{}

// ChooseMode asks whether to start in Supervised mode (the default).
func (DialogApprover) ChooseMode(ctx context.Context) (proto.Mode, error) {
	yes, err := askTTY(ctx, "RemoteHelp: Start this session in Supervised mode? Yes = Supervised (recommended), No = Auto [Y/n] ", true)
	if err != nil || yes {
		return proto.ModeSupervised, err
	}
	return proto.ModeAuto, nil
}

// Approve shows the computer, the action, the reason, the agent's note and
// the script or file; the default is No.
func (DialogApprover) Approve(ctx context.Context, a Approval) (bool, error) {
	return askTTY(ctx, "RemoteHelp: "+approvalText(a)+" [y/N] ", false)
}

// ConfirmPermanent asks whether to set up permanent access; the default is
// No.
func (DialogApprover) ConfirmPermanent(ctx context.Context, r PermanentRequest) (bool, error) {
	return askTTY(ctx, "RemoteHelp: "+permanentText(r)+" [y/N] ", false)
}

func askTTY(ctx context.Context, prompt string, def bool) (bool, error) {
	if err := ctx.Err(); err != nil {
		return false, err
	}
	tty, err := os.OpenFile("/dev/tty", os.O_RDWR, 0)
	if err != nil {
		return false, err
	}
	defer tty.Close()
	if _, err := fmt.Fprint(tty, "\n"+prompt); err != nil {
		return false, err
	}
	line, err := bufio.NewReader(tty).ReadString('\n')
	if err != nil && line == "" {
		return false, err
	}
	switch strings.ToLower(strings.TrimSpace(line)) {
	case "y", "yes":
		return true, nil
	case "n", "no":
		return false, nil
	case "":
		return def, nil
	}
	return def, nil // anything else counts as the safe default
}
