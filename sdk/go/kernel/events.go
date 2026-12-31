package kernel

import (
	"context"
	"errors"
	"fmt"
	"io"
	"iter"
	"strconv"
	"time"

	"github.com/grusmi/grusmi/sdk/go/grusmiv1"
)

type Event interface {
	event()
}

type Item struct {
	Number uint32
	Total  uint32
}

type InstructionStarted struct {
	Line uint32
	Text string
	Item Item
}

type LoopAdvanced struct {
	Line  uint32
	Text  string
	Done  uint32
	Total uint32
}

type InstructionEnded struct {
	Line       uint32
	OK         bool
	Core       string
	Elapsed    time.Duration
	CostMicros uint64
	Excerpt    Untrusted
	Item       Item
}

type ActionOutcome string

const (
	OutcomeDone    ActionOutcome = "done"
	OutcomeRefused ActionOutcome = "refused"
	OutcomeBlocked ActionOutcome = "blocked"
)

type ToolStarted struct {
	Tool        string
	Line        uint32
	Target      Untrusted
	ActionsLeft *uint32
	Item        Item
}

type ToolFinished struct {
	Tool        string
	Line        uint32
	Target      Untrusted
	ActionsLeft *uint32
	Outcome     ActionOutcome
	Item        Item
}

type Blocked struct {
	Line  uint32
	Block Block
	Item  Item
}

type Migrated struct {
	Line uint32
	From string
	To   string
	Item Item
}

type Waiting struct {
	Request  Untrusted
	Approval bool
}

type Finished struct {
	State   State
	Failure Untrusted
	Blocked []Block
}

func (InstructionStarted) event() {}
func (LoopAdvanced) event()       {}
func (InstructionEnded) event()   {}
func (ToolStarted) event()        {}
func (ToolFinished) event()       {}
func (Blocked) event()            {}
func (Migrated) event()           {}
func (Waiting) event()            {}
func (Finished) event()           {}

func (c *Client) events(ctx context.Context, job uint64) iter.Seq2[Event, error] {
	return func(yield func(Event, error) bool) {
		ctx, cancel := context.WithCancel(ctx)
		defer cancel()
		stream, err := c.api.Events(ctx, &grusmiv1.EventsRequest{Job: &job})
		if err != nil {
			yield(nil, fmt.Errorf("job %d: %w", job, c.translate(ctx, err)))
			return
		}
		for {
			message, err := stream.Recv()
			if errors.Is(err, io.EOF) {
				err = io.ErrUnexpectedEOF
			}
			if err != nil {
				yield(nil, fmt.Errorf("job %d: %w", job, c.translate(ctx, err)))
				return
			}
			event, err := c.event(message)
			if err != nil {
				yield(nil, err)
				return
			}
			if event == nil {
				continue
			}
			_, last := event.(Finished)
			if !yield(event, nil) || last {
				return
			}
		}
	}
}

func (c *Client) event(message *grusmiv1.JobEvent) (Event, error) {
	switch event := message.Event.(type) {
	case *grusmiv1.JobEvent_InstructionStarted:
		started := event.InstructionStarted
		return InstructionStarted{Line: started.GetLine(), Text: started.GetText(), Item: itemOf(started.GetItem())}, nil
	case *grusmiv1.JobEvent_LoopAdvanced:
		moved := event.LoopAdvanced
		return LoopAdvanced{Line: moved.GetLine(), Text: moved.GetText(), Done: moved.GetDone(), Total: moved.GetTotal()}, nil
	case *grusmiv1.JobEvent_InstructionEnded:
		ended := event.InstructionEnded
		return InstructionEnded{
			Line:       ended.GetLine(),
			OK:         ended.GetOk(),
			Core:       ended.GetCore(),
			Elapsed:    time.Duration(ended.GetElapsedMs()) * time.Millisecond,
			CostMicros: ended.GetCostMicros(),
			Excerpt:    newUntrusted(ended.GetExcerpt()),
			Item:       itemOf(ended.GetItem()),
		}, nil
	case *grusmiv1.JobEvent_ToolStarted:
		started := event.ToolStarted
		return ToolStarted{
			Tool:        started.GetTool(),
			Line:        started.GetLine(),
			Target:      newUntrusted(started.GetTarget()),
			ActionsLeft: started.ActionsLeft,
			Item:        itemOf(started.GetItem()),
		}, nil
	case *grusmiv1.JobEvent_ToolFinished:
		finished := event.ToolFinished
		return ToolFinished{
			Tool:        finished.GetTool(),
			Line:        finished.GetLine(),
			Target:      newUntrusted(finished.GetTarget()),
			ActionsLeft: finished.ActionsLeft,
			Outcome:     outcomeOf(finished.GetOutcome()),
			Item:        itemOf(finished.GetItem()),
		}, nil
	case *grusmiv1.JobEvent_Blocked:
		blocked := event.Blocked
		return Blocked{Line: blocked.GetLine(), Block: blockOf(blocked.GetBlock()), Item: itemOf(blocked.GetItem())}, nil
	case *grusmiv1.JobEvent_Migrated:
		moved := event.Migrated
		return Migrated{Line: moved.GetLine(), From: moved.GetFrom(), To: moved.GetTo(), Item: itemOf(moved.GetItem())}, nil
	case *grusmiv1.JobEvent_Waiting:
		return Waiting{Request: newUntrusted(event.Waiting.GetRequest()), Approval: event.Waiting.GetApproval()}, nil
	case *grusmiv1.JobEvent_Finished:
		result := event.Finished
		state, err := c.state(result.GetState())
		if err != nil {
			return nil, fmt.Errorf("job %d: %w", message.Job, err)
		}
		return Finished{
			State:   state,
			Failure: newUntrusted(result.GetFailure()),
			Blocked: blocksOf(result.GetBlocked()),
		}, nil
	}
	return nil, nil
}

func itemOf(item *grusmiv1.Item) Item {
	return Item{Number: item.GetNumber(), Total: item.GetTotal()}
}

func outcomeOf(outcome grusmiv1.ActionOutcome) ActionOutcome {
	switch outcome {
	case grusmiv1.ActionOutcome_ACTION_OUTCOME_UNSPECIFIED:
		return ""
	case grusmiv1.ActionOutcome_ACTION_OUTCOME_DONE:
		return OutcomeDone
	case grusmiv1.ActionOutcome_ACTION_OUTCOME_REFUSED:
		return OutcomeRefused
	case grusmiv1.ActionOutcome_ACTION_OUTCOME_BLOCKED:
		return OutcomeBlocked
	}
	return ActionOutcome(strconv.Itoa(int(outcome)))
}
