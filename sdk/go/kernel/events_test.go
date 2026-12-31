package kernel_test

import (
	"context"
	"errors"
	"reflect"
	"testing"
	"time"

	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"
	"google.golang.org/protobuf/encoding/protowire"
	"google.golang.org/protobuf/proto"

	"github.com/grusmi/grusmi/sdk/go/grusmiv1"
	"github.com/grusmi/grusmi/sdk/go/kernel"
)

func subscribed(job uint64) *grusmiv1.JobEvent {
	return &grusmiv1.JobEvent{Job: job, Event: &grusmiv1.JobEvent_Subscribed{Subscribed: &grusmiv1.Subscribed{}}}
}

func ended(job uint64) *grusmiv1.JobEvent {
	return &grusmiv1.JobEvent{Job: job, Event: &grusmiv1.JobEvent_Finished{Finished: &grusmiv1.JobFinished{State: grusmiv1.JobState_JOB_STATE_DONE}}}
}

func tool(name string) *grusmiv1.JobEvent {
	return &grusmiv1.JobEvent{Job: 7, Event: &grusmiv1.JobEvent_ToolStarted{ToolStarted: &grusmiv1.ToolStarted{Tool: name}}}
}

func unknownEvent(t *testing.T) *grusmiv1.JobEvent {
	t.Helper()
	event := &grusmiv1.JobEvent{Job: 7}
	raw := protowire.AppendTag(nil, 99, protowire.BytesType)
	event.ProtoReflect().SetUnknown(protowire.AppendBytes(raw, []byte("new")))
	return event
}

func streaming(events ...*grusmiv1.JobEvent) func(*grusmiv1.EventsRequest, eventStream) error {
	return func(_ *grusmiv1.EventsRequest, stream eventStream) error {
		for _, event := range events {
			if err := stream.Send(event); err != nil {
				return err
			}
		}
		return nil
	}
}

func collect(t *testing.T, fake *fakeKernel) ([]kernel.Event, error) {
	t.Helper()
	fake.launch = launching(7)
	job := launchJob(t, serve(t, fake))
	var seen []kernel.Event
	for event, err := range job.Events(context.Background()) {
		if err != nil {
			return seen, err
		}
		seen = append(seen, event)
	}
	return seen, nil
}

func TestEventsEndAfterFinished(t *testing.T) {
	block := &grusmiv1.Block{Operation: "fs.write", Target: "note.txt", Cause: grusmiv1.BlockCause_BLOCK_CAUSE_SCOPE}
	failed := &grusmiv1.JobFinished{State: grusmiv1.JobState_JOB_STATE_FAILED, Failure: "boom", Blocked: []*grusmiv1.Block{block}}
	var asked *grusmiv1.EventsRequest
	send := streaming(
		subscribed(7),
		&grusmiv1.JobEvent{Job: 7, Event: &grusmiv1.JobEvent_InstructionStarted{InstructionStarted: &grusmiv1.InstructionStarted{Line: 4, Text: "Find it"}}},
		tool("fs.write"),
		&grusmiv1.JobEvent{Job: 7, Event: &grusmiv1.JobEvent_ToolFinished{ToolFinished: &grusmiv1.ToolFinished{Tool: "fs.write"}}},
		&grusmiv1.JobEvent{Job: 7, Event: &grusmiv1.JobEvent_Blocked{Blocked: &grusmiv1.Blocked{Line: proto.Uint32(4), Block: block}}},
		&grusmiv1.JobEvent{Job: 7, Event: &grusmiv1.JobEvent_ToolStarted{ToolStarted: &grusmiv1.ToolStarted{Tool: "game.place", Line: proto.Uint32(4), Target: "cell 5", ActionsLeft: proto.Uint32(0)}}},
		&grusmiv1.JobEvent{Job: 7, Event: &grusmiv1.JobEvent_ToolFinished{ToolFinished: &grusmiv1.ToolFinished{Tool: "game.place", Line: proto.Uint32(4), Target: "cell 5", ActionsLeft: proto.Uint32(0), Outcome: grusmiv1.ActionOutcome_ACTION_OUTCOME_REFUSED}}},
		&grusmiv1.JobEvent{Job: 7, Event: &grusmiv1.JobEvent_Migrated{Migrated: &grusmiv1.Migrated{From: "cloud", To: "local"}}},
		&grusmiv1.JobEvent{Job: 7, Event: &grusmiv1.JobEvent_Waiting{Waiting: &grusmiv1.Waiting{Request: "fs.write a", Approval: true}}},
		&grusmiv1.JobEvent{Job: 7, Event: &grusmiv1.JobEvent_InstructionEnded{InstructionEnded: &grusmiv1.InstructionEnded{Line: 4, Core: "local", ElapsedMs: 1500, CostMicros: 3, Excerpt: "no"}}},
		&grusmiv1.JobEvent{Job: 7, Event: &grusmiv1.JobEvent_Finished{Finished: failed}},
		tool("after the end"),
	)

	seen, err := collect(t, &fakeKernel{events: func(in *grusmiv1.EventsRequest, stream eventStream) error {
		asked = in
		return send(in, stream)
	}})

	if err != nil {
		t.Fatalf("events: %v", err)
	}
	if asked.Job == nil || *asked.Job != 7 {
		t.Fatalf("the stream asked for %v", asked)
	}
	blocked := kernel.Block{Operation: "fs.write", Target: untrusted(t, "note.txt"), Cause: kernel.CauseScope}
	want := []kernel.Event{
		kernel.InstructionStarted{Line: 4, Text: "Find it"},
		kernel.ToolStarted{Tool: "fs.write"},
		kernel.ToolFinished{Tool: "fs.write"},
		kernel.Blocked{Line: 4, Block: blocked},
		kernel.ToolStarted{Tool: "game.place", Line: 4, Target: untrusted(t, "cell 5"), ActionsLeft: proto.Uint32(0)},
		kernel.ToolFinished{Tool: "game.place", Line: 4, Target: untrusted(t, "cell 5"), ActionsLeft: proto.Uint32(0), Outcome: kernel.OutcomeRefused},
		kernel.Migrated{From: "cloud", To: "local"},
		kernel.Waiting{Request: untrusted(t, "fs.write a"), Approval: true},
		kernel.InstructionEnded{Line: 4, Core: "local", Elapsed: 1500 * time.Millisecond, CostMicros: 3, Excerpt: untrusted(t, "no")},
		kernel.Finished{State: kernel.StateFailed, Failure: untrusted(t, "boom"), Blocked: []kernel.Block{blocked}},
	}
	if !reflect.DeepEqual(seen, want) {
		t.Fatalf("events = %+v\nwant %+v", seen, want)
	}
}

func TestAnUnknownEventIsSkipped(t *testing.T) {
	seen, err := collect(t, &fakeKernel{events: streaming(subscribed(7), unknownEvent(t), tool("fs.read"), ended(7))})

	if err != nil || len(seen) != 2 || seen[0] != (kernel.ToolStarted{Tool: "fs.read"}) {
		t.Fatalf("events = %+v, %v", seen, err)
	}
}

func TestAStreamThatBreaksIsAnError(t *testing.T) {
	for name, events := range map[string]func(*grusmiv1.EventsRequest, eventStream) error{
		"refused": func(*grusmiv1.EventsRequest, eventStream) error {
			return status.Error(codes.NotFound, "no job 7")
		},
		"closed early": streaming(subscribed(7), tool("fs.read")),
	} {
		t.Run(name, func(t *testing.T) {
			_, err := collect(t, &fakeKernel{events: events})

			if err == nil || name == "refused" && !errors.Is(err, kernel.ErrNotFound) {
				t.Fatalf("error = %v", err)
			}
		})
	}
}

func TestBreakingOutOfEventsReleasesTheStream(t *testing.T) {
	released := make(chan struct{})
	client := serve(t, &fakeKernel{
		launch: launching(7),
		events: func(_ *grusmiv1.EventsRequest, stream eventStream) error {
			defer close(released)
			for _, event := range []*grusmiv1.JobEvent{subscribed(7), tool("fs.read")} {
				if err := stream.Send(event); err != nil {
					return err
				}
			}
			<-stream.Context().Done()
			return stream.Context().Err()
		},
	})

	for range launchJob(t, client).Events(context.Background()) {
		break
	}

	receive(t, released, "the stream stayed open after the loop")
}

func receive(t *testing.T, channel <-chan struct{}, failure string) {
	t.Helper()
	select {
	case <-channel:
	case <-time.After(20 * time.Second):
		t.Fatal(failure)
	}
}

func TestTheEventsOfALoopTellTheItemAndItsProgress(t *testing.T) {
	item := &grusmiv1.Item{Number: 2, Total: 5}
	block := &grusmiv1.Block{Operation: "fs.write", Cause: grusmiv1.BlockCause_BLOCK_CAUSE_GRANT}
	seen, err := collect(t, &fakeKernel{events: streaming(
		subscribed(7),
		&grusmiv1.JobEvent{Job: 7, Event: &grusmiv1.JobEvent_LoopAdvanced{LoopAdvanced: &grusmiv1.LoopAdvanced{Line: 3, Text: "For each note:", Done: 1, Total: 5}}},
		&grusmiv1.JobEvent{Job: 7, Event: &grusmiv1.JobEvent_InstructionStarted{InstructionStarted: &grusmiv1.InstructionStarted{Line: 4, Text: "Find it", Item: item}}},
		&grusmiv1.JobEvent{Job: 7, Event: &grusmiv1.JobEvent_Blocked{Blocked: &grusmiv1.Blocked{Line: proto.Uint32(4), Block: block, Item: item}}},
		&grusmiv1.JobEvent{Job: 7, Event: &grusmiv1.JobEvent_Migrated{Migrated: &grusmiv1.Migrated{Line: proto.Uint32(4), From: "cloud", To: "local", Item: item}}},
		&grusmiv1.JobEvent{Job: 7, Event: &grusmiv1.JobEvent_InstructionEnded{InstructionEnded: &grusmiv1.InstructionEnded{Line: 4, Ok: true, Item: item}}},
		ended(7),
	)})
	if err != nil {
		t.Fatalf("events: %v", err)
	}

	second := kernel.Item{Number: 2, Total: 5}
	want := []kernel.Event{
		kernel.LoopAdvanced{Line: 3, Text: "For each note:", Done: 1, Total: 5},
		kernel.InstructionStarted{Line: 4, Text: "Find it", Item: second},
		kernel.Blocked{Line: 4, Block: kernel.Block{Operation: "fs.write", Cause: kernel.CauseGrant}, Item: second},
		kernel.Migrated{Line: 4, From: "cloud", To: "local", Item: second},
		kernel.InstructionEnded{Line: 4, OK: true, Item: second},
		kernel.Finished{State: kernel.StateDone},
	}
	if !reflect.DeepEqual(seen, want) {
		t.Fatalf("events = %+v\nwant %+v", seen, want)
	}
}
