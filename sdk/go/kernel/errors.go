package kernel

import (
	"context"
	"errors"
	"fmt"

	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"
)

var (
	ErrNotFound         = errors.New("not found")
	ErrPermissionDenied = errors.New("permission denied")
	ErrChanged          = errors.New("program changed")
	ErrInvalidArgument  = errors.New("invalid argument")
	ErrAlreadyExists    = errors.New("already exists")
	ErrBlocked          = errors.New("blocked by the kernel")
	ErrLost             = errors.New("job lost")
	ErrOtherProgram     = errors.New("job of another program")
	ErrClosed           = errors.New("the client is closed")
	ErrTooLarge         = errors.New("too large for a message")
)

type ProgramError struct {
	Job     uint64
	State   State
	Failure Untrusted
	Blocked []Block
}

func (e *ProgramError) Error() string {
	return fmt.Sprintf("job %d %s: %s", e.Job, e.State, e.Failure)
}

func (e *ProgramError) Is(target error) bool {
	switch target {
	case ErrBlocked:
		return len(e.Blocked) > 0
	case ErrLost:
		return e.State == StateLost
	}
	return false
}

var sentinels = map[codes.Code]error{
	codes.NotFound:           ErrNotFound,
	codes.PermissionDenied:   ErrPermissionDenied,
	codes.FailedPrecondition: ErrChanged,
	codes.InvalidArgument:    ErrInvalidArgument,
	codes.AlreadyExists:      ErrAlreadyExists,
}

func (c *Client) translateResult(ctx context.Context, err error) error {
	if st, ok := status.FromError(err); ok && (st.Code() == codes.ResourceExhausted || st.Code() == codes.OutOfRange) {
		return fmt.Errorf("%w: %s", ErrTooLarge, st.Message())
	}
	return c.translate(ctx, err)
}

func (c *Client) translate(ctx context.Context, err error) error {
	if err == nil {
		return nil
	}
	code := status.Code(err)
	if c.ctx.Err() != nil && (code == codes.Canceled || code == codes.Unavailable) {
		return ErrClosed
	}
	if ctx.Err() != nil && (code == codes.Canceled || code == codes.DeadlineExceeded) {
		return fmt.Errorf("kernel %s: %w", c.socket, ctx.Err())
	}
	if code == codes.DeadlineExceeded {
		return fmt.Errorf("kernel %s: %w", c.socket, context.DeadlineExceeded)
	}
	st, ok := status.FromError(err)
	if !ok {
		return fmt.Errorf("kernel %s: %w", c.socket, err)
	}
	if sentinel, known := sentinels[st.Code()]; known {
		return fmt.Errorf("%w: %s", sentinel, st.Message())
	}
	return fmt.Errorf("kernel %s: %w", c.socket, err)
}
