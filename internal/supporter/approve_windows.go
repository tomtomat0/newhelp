package supporter

import (
	"context"

	"golang.org/x/sys/windows"

	"github.com/tomtomat0/newhelp/internal/proto"
)

const idYes = 6 // MessageBox return value for the Yes button

var _ Approver = DialogApprover{}

// DialogApprover asks the human supporter with Windows message boxes. A box
// cannot be cancelled once shown, so ctx is only checked before showing it.
type DialogApprover struct{}

// ChooseMode asks whether to start in Supervised mode (the default button).
func (DialogApprover) ChooseMode(ctx context.Context) (proto.Mode, error) {
	yes, err := messageBox(ctx,
		"Start this session in Supervised mode?\n\nYes = Supervised (recommended), No = Auto",
		windows.MB_DEFBUTTON1)
	if err != nil || yes {
		return proto.ModeSupervised, err
	}
	return proto.ModeAuto, nil
}

// Approve shows the computer, the reason and the script, with No as the
// default button.
func (DialogApprover) Approve(ctx context.Context, sessionID, computer, script, reason string) (bool, error) {
	return messageBox(ctx, approvalText(sessionID, computer, script, reason), windows.MB_DEFBUTTON2)
}

func messageBox(ctx context.Context, text string, defButton uint32) (bool, error) {
	if err := ctx.Err(); err != nil {
		return false, err
	}
	t, err := windows.UTF16PtrFromString(text)
	if err != nil {
		return false, err
	}
	title, _ := windows.UTF16PtrFromString("RemoteHelp")
	ret, err := windows.MessageBox(0, t, title,
		windows.MB_YESNO|windows.MB_ICONQUESTION|windows.MB_TOPMOST|windows.MB_SETFOREGROUND|defButton)
	if ret == 0 {
		return false, err
	}
	return ret == idYes, nil
}
