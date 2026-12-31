//go:build e2e

package e2e_test

import (
	"context"
	"errors"
	"slices"
	"syscall"
	"testing"
	"time"

	"github.com/grusmi/grusmi/sdk/go/e2e/diagnose"
	"github.com/grusmi/grusmi/sdk/go/kernel"
)

const said = "line 6(4,a slow cart)"

var ticket = diagnose.Input{Ticket: "a slow cart", Priority: 4}

func requireDiagnosis(t *testing.T, output diagnose.Output, err error) {
	t.Helper()
	if err != nil {
		t.Fatalf("the diagnosis failed: %v", err)
	}
	if output.Cause.Unverified() != said || output.Module.Unverified() != said {
		t.Fatalf("text = %s and %s, want %q", output.Cause, output.Module, said)
	}
	if output.Severity != 1 || output.Kind != diagnose.OutputKindBug {
		t.Fatalf("severity = %d, kind = %q", output.Severity, output.Kind)
	}
	if len(output.Files) != 1 || output.Files[0].Unverified() != said {
		t.Fatalf("files = %v", output.Files)
	}
}

func launch(t *testing.T, client *kernel.Client, options ...kernel.Option) *diagnose.Job {
	t.Helper()
	job, err := diagnose.Launch(timeout(t), client, ticket, options...)
	if err != nil {
		t.Fatalf("launch: %v", err)
	}
	return job
}

func requireDone(t *testing.T, ctx context.Context, done <-chan struct{}) {
	t.Helper()
	select {
	case <-done:
	case <-ctx.Done():
		t.Fatal("the job ended and its channel stayed open")
	}
}

func TestATypedProgramReturnsItsStruct(t *testing.T) {
	_, _, client := ready(t, "diagnose")
	requireFreshStub(t, client, "diagnose", "diagnose/diagnose.go")

	output, err := diagnose.Run(timeout(t), client, ticket)

	requireDiagnosis(t, output, err)
	_, err = diagnose.Run(timeout(t), client, diagnose.Input{Ticket: "x", Priority: 9})
	if !errors.Is(err, kernel.ErrInvalidArgument) {
		t.Fatalf("a priority of 9 gave %v, want ErrInvalidArgument", err)
	}
}

func TestALaunchedJobIsReattachedByItsNumber(t *testing.T) {
	d, core, client := ready(t, "diagnose")
	ctx := timeout(t)
	release := core.hold()
	defer release()
	id := launch(t, client).ID()
	if err := client.Close(); err != nil {
		t.Fatalf("close: %v", err)
	}

	job, err := diagnose.Attach(ctx, d.dial(), id)
	if err != nil {
		t.Fatalf("attach: %v", err)
	}
	if state, err := job.Status(ctx); err != nil || state != kernel.StateRunning {
		t.Fatalf("status = %q, %v, want running", state, err)
	}
	release()

	output, err := job.Wait(ctx)
	requireDiagnosis(t, output, err)
	if _, err := diagnose.Attach(ctx, d.dial(), id+1); !errors.Is(err, kernel.ErrNotFound) {
		t.Fatalf("attach to an unknown job gave %v", err)
	}
}

func TestDoneAndEventsOfARealJob(t *testing.T) {
	_, core, client := ready(t, "diagnose")
	ctx := timeout(t)
	release := core.hold()
	defer release()
	job := launch(t, client)
	done := job.Done()
	select {
	case <-done:
		t.Fatal("the channel closed while the job was running")
	default:
	}

	var seen []kernel.Event
	for event, err := range job.Events(ctx) {
		if err != nil {
			t.Fatalf("events: %v", err)
		}
		seen = append(seen, event)
		if _, started := event.(kernel.InstructionStarted); started {
			release()
		}
	}

	if len(seen) != 3 {
		t.Fatalf("events = %+v, want a start, an end and the result", seen)
	}
	started, _ := seen[0].(kernel.InstructionStarted)
	ended, _ := seen[1].(kernel.InstructionEnded)
	finished, _ := seen[2].(kernel.Finished)
	if started.Line != 6 || ended.Line != 6 || !ended.OK || ended.Core != "fake" || finished.State != kernel.StateDone {
		t.Fatalf("events = %+v", seen)
	}
	requireDone(t, ctx, done)
	requireDone(t, ctx, launch(t, client).Done())
	output, err := job.Wait(ctx)
	requireDiagnosis(t, output, err)
}

func TestAReattachedJobSurvivesARestart(t *testing.T) {
	d, core, client := ready(t, "diagnose")
	ctx := timeout(t)
	finished := launch(t, client, kernel.WithRequestID("finished"))
	output, err := finished.Wait(ctx)
	requireDiagnosis(t, output, err)
	release := core.hold()
	defer release()
	running := launch(t, client, kernel.WithRequestID("running"))
	done := running.Done()

	d.restart()
	release()

	requireDone(t, ctx, done)
	other := d.dial()
	for _, id := range []uint64{finished.ID(), running.ID()} {
		job, err := diagnose.Attach(ctx, other, id)
		if err != nil {
			t.Fatalf("attach to job %d: %v", id, err)
		}
		output, err := job.Wait(ctx)
		requireDiagnosis(t, output, err)
	}
	served := core.requests()
	again := []uint64{
		launch(t, other, kernel.WithRequestID("finished")).ID(),
		launch(t, other, kernel.WithRequestID("running")).ID(),
	}
	if !slices.Equal(again, []uint64{finished.ID(), running.ID()}) || core.requests() != served {
		t.Fatalf("the repeated launches gave jobs %v and %d new requests", again, core.requests()-served)
	}
}

func TestAJobSurvivesItsDriverBeingKilled(t *testing.T) {
	d, core, client := ready(t, "diagnose")
	ctx := timeout(t)
	release := core.hold()
	defer release()
	job := launch(t, client)
	for core.requests() == 0 {
		select {
		case <-ctx.Done():
			t.Fatal("the model was never asked")
		case <-time.After(10 * time.Millisecond):
		}
	}
	before := d.driver()
	if before.State != "ready" || before.Generation != 1 || before.PID == 0 {
		t.Fatalf("the process of the driver = %+v", before)
	}

	if err := syscall.Kill(before.PID, syscall.SIGKILL); err != nil {
		t.Fatalf("kill the driver: %v", err)
	}
	release()

	output, err := job.Wait(ctx)
	requireDiagnosis(t, output, err)
	after := d.driver()
	if after.State != "ready" || after.Generation != 2 || after.PID == before.PID {
		t.Fatalf("the process of the driver = %+v", after)
	}
}

func TestAReaderCannotLaunch(t *testing.T) {
	d, core, client := ready(t, "diagnose")
	d.allowThisTest("diagnose", "--read")

	if _, err := client.Describe(timeout(t), "diagnose"); err != nil {
		t.Fatalf("describe: %v", err)
	}
	_, err := diagnose.Launch(timeout(t), client, ticket)

	if !errors.Is(err, kernel.ErrPermissionDenied) || core.requests() != 0 {
		t.Fatalf("a reader launched: %v, %d requests", err, core.requests())
	}
}

func TestAnAnswerOverTheLimitOnlyFailsItsJob(t *testing.T) {
	const fields, limit = 3, 4 << 20
	_, core, client := ready(t, "diagnose")
	ctx := timeout(t)

	core.speech.Store(limit)
	endless := launch(t, client)
	requireDone(t, ctx, endless.Done())
	var failed *kernel.ProgramError
	if _, err := endless.Wait(ctx); !errors.As(err, &failed) || failed.State != kernel.StateFailed {
		t.Fatalf("an answer over the limit gave %v, want a failed job", err)
	}

	core.speech.Store(limit/fields - 1024)
	long := launch(t, client)
	requireDone(t, ctx, long.Done())
	output, err := long.Wait(ctx)
	if err != nil || len(output.Cause.Unverified()) != limit/fields-1024 {
		t.Fatalf("an answer under the limit gave %d bytes, %v", len(output.Cause.Unverified()), err)
	}
}
