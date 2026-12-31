package kernel_test

import (
	"context"
	"errors"
	"path/filepath"
	"runtime"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"

	"github.com/grusmi/grusmi/sdk/go/grusmiv1"
	"github.com/grusmi/grusmi/sdk/go/kernel"
)

func counting() func(*grusmiv1.LaunchRequest) (*grusmiv1.LaunchReply, error) {
	var next atomic.Uint64
	return func(*grusmiv1.LaunchRequest) (*grusmiv1.LaunchReply, error) {
		return &grusmiv1.LaunchReply{Job: next.Add(1)}, nil
	}
}

func inState(state *atomic.Int32, asked *atomic.Int64) func(*grusmiv1.StatusRequest) (*grusmiv1.StatusReply, error) {
	return func(in *grusmiv1.StatusRequest) (*grusmiv1.StatusReply, error) {
		asked.Add(1)
		return &grusmiv1.StatusReply{Job: in.Job, State: grusmiv1.JobState(state.Load())}, nil
	}
}

func stateOf(state grusmiv1.JobState) *atomic.Int32 {
	var value atomic.Int32
	value.Store(int32(state))
	return &value
}

func eventually(t *testing.T, failure string, reached func() bool) {
	t.Helper()
	deadline := time.Now().Add(20 * time.Second)
	for !reached() {
		if time.Now().After(deadline) {
			t.Fatal(failure)
		}
		time.Sleep(5 * time.Millisecond)
	}
}

func open(t *testing.T, channel <-chan struct{}) {
	t.Helper()
	select {
	case <-channel:
		t.Fatal("the channel closed before the job ended")
	case <-time.After(100 * time.Millisecond):
	}
}

func untilTheClientLeaves(stream eventStream) error {
	<-stream.Context().Done()
	return stream.Context().Err()
}

func TestDoneUsesOneStreamForManyJobs(t *testing.T) {
	const jobs = 200
	var streams, asked atomic.Int64
	var requested atomic.Pointer[grusmiv1.EventsRequest]
	finish := make(chan struct{})
	client := serve(t, &fakeKernel{
		launch: counting(),
		status: inState(stateOf(grusmiv1.JobState_JOB_STATE_RUNNING), &asked),
		events: func(in *grusmiv1.EventsRequest, stream eventStream) error {
			streams.Add(1)
			requested.Store(in)
			if err := stream.Send(subscribed(0)); err != nil {
				return err
			}
			<-finish
			for job := range uint64(jobs) {
				for _, event := range []*grusmiv1.JobEvent{tool("fs.read"), ended(job + 1)} {
					if err := stream.Send(event); err != nil {
						return err
					}
				}
			}
			return untilTheClientLeaves(stream)
		},
	})
	launched := make([]*kernel.Job[diagnosis], jobs)
	for i := range launched {
		launched[i] = launchJob(t, client)
	}
	before := runtime.NumGoroutine()

	for _, job := range launched {
		if job.Done() != job.Done() {
			t.Fatal("two calls gave two channels")
		}
	}

	eventually(t, "the watcher did not ask for every job", func() bool { return asked.Load() == jobs })
	eventually(t, "waiting for many jobs keeps more than 5 goroutines", func() bool {
		return runtime.NumGoroutine() <= before+5
	})
	open(t, launched[0].Done())
	close(finish)
	for _, job := range launched {
		receive(t, job.Done(), "a finished job did not close its channel")
	}
	if streams.Load() != 1 || requested.Load().Job != nil {
		t.Fatalf("%d streams, the last one for %v", streams.Load(), requested.Load())
	}
	if asked.Load() != jobs {
		t.Fatalf("%d status calls for %d jobs", asked.Load(), jobs)
	}
}

func TestDoneClosesForAJobThatEndedBeforeTheSubscription(t *testing.T) {
	for name, answer := range map[string]func(*grusmiv1.StatusRequest) (*grusmiv1.StatusReply, error){
		"done": inState(stateOf(grusmiv1.JobState_JOB_STATE_DONE), new(atomic.Int64)),
		"lost": inState(stateOf(grusmiv1.JobState_JOB_STATE_LOST), new(atomic.Int64)),
		"a terminal state the sdk does not know": func(in *grusmiv1.StatusRequest) (*grusmiv1.StatusReply, error) {
			return &grusmiv1.StatusReply{Job: in.Job, State: 42, Terminal: true}, nil
		},
		"not found": func(*grusmiv1.StatusRequest) (*grusmiv1.StatusReply, error) {
			return nil, status.Error(codes.NotFound, "no job 1")
		},
	} {
		t.Run(name, func(t *testing.T) {
			client := serve(t, &fakeKernel{
				launch: counting(),
				status: answer,
				events: func(_ *grusmiv1.EventsRequest, stream eventStream) error {
					if err := stream.Send(subscribed(0)); err != nil {
						return err
					}
					return untilTheClientLeaves(stream)
				},
			})

			receive(t, launchJob(t, client).Done(), "the channel stayed open")
			receive(t, launchJob(t, client).Done(), "a job added to a live stream stayed open")
		})
	}
}

func TestDoneStaysOpenForAStateThatIsNotTerminal(t *testing.T) {
	for name, state := range map[string]grusmiv1.JobState{
		"unspecified":                   grusmiv1.JobState_JOB_STATE_UNSPECIFIED,
		"a state the sdk does not know": 42,
	} {
		t.Run(name, func(t *testing.T) {
			var asked atomic.Int64
			finish := make(chan struct{})
			client := serve(t, &fakeKernel{
				launch: launching(7),
				status: inState(stateOf(state), &asked),
				events: func(_ *grusmiv1.EventsRequest, stream eventStream) error {
					if err := stream.Send(subscribed(0)); err != nil {
						return err
					}
					<-finish
					if err := stream.Send(ended(7)); err != nil {
						return err
					}
					return untilTheClientLeaves(stream)
				},
			})
			finished := launchJob(t, client).Done()
			eventually(t, "the job was not checked", func() bool { return asked.Load() > 0 })

			open(t, finished)
			close(finish)

			receive(t, finished, "the end of the job did not close the channel")
			if asked.Load() != 1 {
				t.Fatalf("the status was asked %d times", asked.Load())
			}
		})
	}
}

func TestTheStatusIsAskedOnlyAfterSubscribing(t *testing.T) {
	var asked atomic.Int64
	allow := make(chan struct{})
	client := serve(t, &fakeKernel{
		launch: counting(),
		status: inState(stateOf(grusmiv1.JobState_JOB_STATE_DONE), &asked),
		events: func(_ *grusmiv1.EventsRequest, stream eventStream) error {
			<-allow
			if err := stream.Send(subscribed(0)); err != nil {
				return err
			}
			return untilTheClientLeaves(stream)
		},
	})

	finished := launchJob(t, client).Done()
	open(t, finished)
	if asked.Load() != 0 {
		t.Fatal("the status was asked before the stream was subscribed")
	}
	close(allow)

	receive(t, finished, "the channel stayed open")
}

func TestDoneSurvivesABrokenStream(t *testing.T) {
	var streams, asked atomic.Int64
	state := stateOf(grusmiv1.JobState_JOB_STATE_RUNNING)
	cut := make(chan struct{})
	client := serve(t, &fakeKernel{
		launch: counting(),
		status: inState(state, &asked),
		events: func(_ *grusmiv1.EventsRequest, stream eventStream) error {
			turn := streams.Add(1)
			if turn == 2 {
				return status.Error(codes.Unavailable, "still down")
			}
			if err := stream.Send(subscribed(0)); err != nil {
				return err
			}
			if turn == 1 {
				<-cut
				return status.Error(codes.ResourceExhausted, "the client reads too slowly; subscribe again")
			}
			return untilTheClientLeaves(stream)
		},
	})
	finished := launchJob(t, client).Done()
	eventually(t, "the job was not checked", func() bool { return asked.Load() == 1 })
	open(t, finished)

	state.Store(int32(grusmiv1.JobState_JOB_STATE_DONE))
	close(cut)

	receive(t, finished, "a job that ended while the stream was down stayed open")
	if streams.Load() != 3 {
		t.Fatalf("streams = %d, want 3", streams.Load())
	}
}

func TestAStatusThatFailsIsAskedAgain(t *testing.T) {
	var asked atomic.Int64
	client := serve(t, &fakeKernel{
		launch: counting(),
		status: func(in *grusmiv1.StatusRequest) (*grusmiv1.StatusReply, error) {
			if asked.Add(1) < 3 {
				return nil, status.Error(codes.Internal, "try later")
			}
			return &grusmiv1.StatusReply{Job: in.Job, State: grusmiv1.JobState_JOB_STATE_DONE}, nil
		},
		events: func(_ *grusmiv1.EventsRequest, stream eventStream) error {
			if err := stream.Send(subscribed(0)); err != nil {
				return err
			}
			return untilTheClientLeaves(stream)
		},
	})

	receive(t, launchJob(t, client).Done(), "the watcher gave up after a failed status")
}

func TestClosingTheClientClosesEveryDone(t *testing.T) {
	client := serve(t, &fakeKernel{
		launch: counting(),
		status: inState(stateOf(grusmiv1.JobState_JOB_STATE_RUNNING), new(atomic.Int64)),
		wait: func(*grusmiv1.WaitRequest) (*grusmiv1.JobResult, error) {
			time.Sleep(200 * time.Millisecond)
			return nil, status.Error(codes.Internal, "the wait was not cut")
		},
		events: func(_ *grusmiv1.EventsRequest, stream eventStream) error {
			if err := stream.Send(subscribed(0)); err != nil {
				return err
			}
			return untilTheClientLeaves(stream)
		},
	})
	jobs := []*kernel.Job[diagnosis]{launchJob(t, client), launchJob(t, client)}
	late := launchJob(t, client)
	channels := []<-chan struct{}{jobs[0].Done(), jobs[1].Done()}
	interrupted := make(chan error, 1)
	go func() {
		_, err := jobs[0].Wait(context.Background())
		interrupted <- err
	}()
	time.Sleep(50 * time.Millisecond)

	if err := client.Close(); err != nil {
		t.Fatalf("close: %v", err)
	}

	for _, channel := range append(channels, late.Done()) {
		receive(t, channel, "a channel stayed open after the client closed")
	}
	if err := <-interrupted; !errors.Is(err, kernel.ErrClosed) {
		t.Fatalf("a wait in progress gave %v, want ErrClosed", err)
	}
	if _, err := jobs[1].Wait(context.Background()); !errors.Is(err, kernel.ErrClosed) {
		t.Fatalf("a later wait gave %v, want ErrClosed", err)
	}
	if err := client.Close(); err != nil {
		t.Fatalf("a second close gave %v", err)
	}
}

func TestAWaitAfterDoneOfAClosedClientIsAlwaysErrClosed(t *testing.T) {
	fake := &fakeKernel{
		launch: counting(),
		status: inState(stateOf(grusmiv1.JobState_JOB_STATE_RUNNING), new(atomic.Int64)),
		wait:   waiting(`{"cause":"a race","severity":4}`),
		events: func(_ *grusmiv1.EventsRequest, stream eventStream) error {
			if err := stream.Send(subscribed(0)); err != nil {
				return err
			}
			return untilTheClientLeaves(stream)
		},
	}
	for range 200 {
		client := serve(t, fake)
		answers := make(chan error, 8)
		for range cap(answers) {
			job := launchJob(t, client)
			finished := job.Done()
			go func() {
				<-finished
				_, err := job.Wait(context.Background())
				answers <- err
			}()
		}

		if err := client.Close(); err != nil {
			t.Fatalf("close: %v", err)
		}

		for range cap(answers) {
			if err := <-answers; !errors.Is(err, kernel.ErrClosed) {
				t.Fatalf("a wait after Done gave %v, want ErrClosed", err)
			}
		}
	}
}

func TestClosingWithoutADaemonClosesDone(t *testing.T) {
	client, err := kernel.Dial(filepath.Join(t.TempDir(), "missing.sock"))
	if err != nil {
		t.Fatalf("dial: %v", err)
	}
	var group sync.WaitGroup
	for id := range uint64(20) {
		group.Go(func() { <-kernel.JobOf[diagnosis](client, id+1).Done() })
	}
	time.Sleep(20 * time.Millisecond)

	if err := client.Close(); err != nil {
		t.Fatalf("close: %v", err)
	}

	finished := make(chan struct{})
	go func() {
		group.Wait()
		close(finished)
	}()
	receive(t, finished, "a channel stayed open after the client closed")
}
