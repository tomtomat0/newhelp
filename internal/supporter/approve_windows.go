package supporter

import (
	"context"

	"golang.org/x/sys/windows"

	"github.com/tomtomat0/newhelp/internal/proto"
)

const idYes = 6 // MessageBox return value for the Yes button

var _ Approver = DialogApprover{}

// DialogApprover asks the human supporter in windows: the mode in a message
// box, changes in the approval dialog (see showApproval).
type DialogApprover struct{}

// ChooseMode asks whether to start in Supervised mode (the default button).
// A message box cannot be cancelled once shown, so ctx is only checked
// before showing it.
func (DialogApprover) ChooseMode(ctx context.Context) (proto.Mode, error) {
	yes, err := messageBox(ctx,
		"Start this session in Supervised mode?\n\nYes = Supervised (recommended), No = Auto",
		windows.MB_DEFBUTTON1)
	if err != nil || yes {
		return proto.ModeSupervised, err
	}
	return proto.ModeAuto, nil
}

// Approve shows the computer, the action, the reason, the agent's note and
// the whole script or file in the approval dialog, with neither button the
// default button and Approve disabled for approveDelay. The dialog closes,
// declining, when ctx ends.
func (DialogApprover) Approve(ctx context.Context, a Approval) (bool, error) {
	return showApproval(ctx, a, approveDelay)
}

// ConfirmPermanent asks whether to set up permanent access, in a message box
// with No as the default button.
func (DialogApprover) ConfirmPermanent(ctx context.Context, r PermanentRequest) (bool, error) {
	return messageBox(ctx, permanentText(r), windows.MB_DEFBUTTON2)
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
