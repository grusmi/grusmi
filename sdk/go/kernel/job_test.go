package kernel_test

import (
	"context"
	"errors"
	"strings"
	"testing"
	"time"

	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"

	"github.com/grusmi/grusmi/sdk/go/grusmiv1"
	"github.com/grusmi/grusmi/sdk/go/kernel"
)

type diagnosis struct {
	Cause    kernel.Untrusted `json:"cause"`
	Severity int64            `json:"severity"`
}

func done(job uint64, output string) *grusmiv1.JobResult {
	return &grusmiv1.JobResult{Job: job, State: grusmiv1.JobState_JOB_STATE_DONE, OutputJson: output}
}

func launching(job uint64) func(*grusmiv1.LaunchRequest) (*grusmiv1.LaunchReply, error) {
	return func(*grusmiv1.LaunchRequest) (*grusmiv1.LaunchReply, error) {
		return &grusmiv1.LaunchReply{Job: job}, nil
	}
}

func waiting(output string) func(*grusmiv1.WaitRequest) (*grusmiv1.JobResult, error) {
	return func(in *grusmiv1.WaitRequest) (*grusmiv1.JobResult, error) {
		return done(in.Job, output), nil
	}
}

func launchJob(t *testing.T, client *kernel.Client) *kernel.Job[diagnosis] {
	t.Helper()
	job, err := kernel.Launch[diagnosis](context.Background(), client, kernel.Request{Program: "diagnose"})
	if err != nil {
		t.Fatalf("launch: %v", err)
	}
	return job
}

func TestWaitReturnsTheTypedOutput(t *testing.T) {
	client := serve(t, &fakeKernel{launch: launching(7), wait: waiting(`{"cause":"a race","severity":4}`)})

	job := launchJob(t, client)
	waited, err := job.Wait(context.Background())
	if err != nil {
		t.Fatalf("wait: %v", err)
	}
	ran, err := kernel.Run[diagnosis](context.Background(), client, kernel.Request{Program: "diagnose"})
	if err != nil {
		t.Fatalf("run: %v", err)
	}

	if job.ID() != 7 || waited.Cause.Unverified() != "a race" || waited.Severity != 4 || ran != waited {
		t.Fatalf("job %d gave %+v and %+v", job.ID(), waited, ran)
	}
}

func TestAnOutputOfAnotherShapeIsAnErrorWithoutItsText(t *testing.T) {
	client := serve(t, &fakeKernel{launch: launching(7), wait: waiting(`{"cause":"hunter2","severity":"hunter2"}`)})

	_, err := launchJob(t, client).Wait(context.Background())

	if err == nil || !strings.Contains(err.Error(), "job 7") || strings.Contains(err.Error(), "hunter2") {
		t.Fatalf("error = %v, want one that names job 7 and not its output", err)
	}
}

func TestAFailedJobIsAProgramError(t *testing.T) {
	client := serve(t, &fakeKernel{
		launch: launching(7),
		wait: func(in *grusmiv1.WaitRequest) (*grusmiv1.JobResult, error) {
			return &grusmiv1.JobResult{Job: in.Job, State: grusmiv1.JobState_JOB_STATE_LOST, Failure: "gone"}, nil
		},
	})

	_, err := launchJob(t, client).Wait(context.Background())

	var failed *kernel.ProgramError
	if !errors.As(err, &failed) || failed.Job != 7 || !errors.Is(err, kernel.ErrLost) {
		t.Fatalf("error = %v, want job 7 lost", err)
	}
}

func TestAttachRejectsAnotherProgramAndAnotherDigest(t *testing.T) {
	client := serve(t, &fakeKernel{
		wait: waiting(`{"cause":"a race","severity":4}`),
		status: func(in *grusmiv1.StatusRequest) (*grusmiv1.StatusReply, error) {
			if in.Job != 7 {
				return nil, status.Errorf(codes.NotFound, "no job %d", in.Job)
			}
			return &grusmiv1.StatusReply{Job: 7, State: grusmiv1.JobState_JOB_STATE_RUNNING, Program: "diagnose", Digest: "abc"}, nil
		},
	})
	ctx := context.Background()

	job, err := kernel.Attach[diagnosis](ctx, client, "diagnose", "abc", 7)
	if err != nil {
		t.Fatalf("attach: %v", err)
	}
	if output, err := job.Wait(ctx); err != nil || output.Severity != 4 {
		t.Fatalf("wait = %+v, %v", output, err)
	}
	for _, tc := range []struct {
		program, digest string
		id              uint64
		want            error
	}{
		{"triage", "abc", 7, kernel.ErrOtherProgram},
		{"diagnose", "def", 7, kernel.ErrChanged},
		{"diagnose", "abc", 8, kernel.ErrNotFound},
	} {
		if _, err := kernel.Attach[diagnosis](ctx, client, tc.program, tc.digest, tc.id); !errors.Is(err, tc.want) {
			t.Fatalf("attach %+v gave %v", tc, err)
		}
	}
}

func TestCancellingTheContextStopsWaitingAndNamesTheJob(t *testing.T) {
	release := make(chan struct{})
	cancelled := false
	client := serve(t, &fakeKernel{
		launch: launching(7),
		wait: func(in *grusmiv1.WaitRequest) (*grusmiv1.JobResult, error) {
			<-release
			return done(in.Job, "{}"), nil
		},
		cancel: func(*grusmiv1.CancelRequest) (*grusmiv1.CancelReply, error) {
			cancelled = true
			return &grusmiv1.CancelReply{}, nil
		},
	})
	defer close(release)

	for _, tc := range []struct {
		name string
		call func(context.Context) error
	}{
		{"wait", func(ctx context.Context) error {
			_, err := launchJob(t, client).Wait(ctx)
			return err
		}},
		{"run", func(ctx context.Context) error {
			_, err := kernel.Run[diagnosis](ctx, client, kernel.Request{Program: "diagnose"})
			return err
		}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			ctx, cancel := context.WithTimeout(context.Background(), 200*time.Millisecond)
			defer cancel()

			err := tc.call(ctx)

			if !errors.Is(err, context.DeadlineExceeded) || !strings.Contains(err.Error(), "job 7") {
				t.Fatalf("error = %v, want a deadline that names job 7", err)
			}
			if cancelled {
				t.Fatal("a cancelled wait stopped the job")
			}
		})
	}
}

func TestStatusAndCancelOfAJob(t *testing.T) {
	var cancelled uint64
	client := serve(t, &fakeKernel{
		launch: launching(7),
		status: func(in *grusmiv1.StatusRequest) (*grusmiv1.StatusReply, error) {
			return &grusmiv1.StatusReply{Job: in.Job, State: grusmiv1.JobState_JOB_STATE_KILLED}, nil
		},
		cancel: func(in *grusmiv1.CancelRequest) (*grusmiv1.CancelReply, error) {
			cancelled = in.Job
			return &grusmiv1.CancelReply{}, nil
		},
	})
	job := launchJob(t, client)

	if err := job.Cancel(context.Background()); err != nil || cancelled != 7 {
		t.Fatalf("cancel reached job %d, %v", cancelled, err)
	}
	if state, err := job.Status(context.Background()); err != nil || state != kernel.StateKilled {
		t.Fatalf("status = %q, %v", state, err)
	}
}
