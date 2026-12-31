package kernel

import (
	"context"
	"sync"
	"time"

	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"

	"github.com/grusmi/grusmi/sdk/go/grusmiv1"
)

const (
	firstRetry = 100 * time.Millisecond
	lastRetry  = 5 * time.Second
)

type watcher struct {
	api        grusmiv1.KernelClient
	ctx        context.Context
	added      chan struct{}
	mu         sync.Mutex
	started    bool
	subscribed bool
	waiting    map[uint64]chan struct{}
	unchecked  []uint64
}

func newWatcher(ctx context.Context, api grusmiv1.KernelClient) *watcher {
	return &watcher{
		api:     api,
		ctx:     ctx,
		added:   make(chan struct{}, 1),
		waiting: make(map[uint64]chan struct{}),
	}
}

func (w *watcher) watch(job uint64) <-chan struct{} {
	w.mu.Lock()
	defer w.mu.Unlock()
	if done, known := w.waiting[job]; known {
		return done
	}
	done := make(chan struct{})
	if w.ctx.Err() != nil {
		close(done)
		return done
	}
	w.waiting[job] = done
	w.unchecked = append(w.unchecked, job)
	if !w.started {
		w.started = true
		go w.follow()
		go w.check()
	}
	w.wake()
	return done
}

func (w *watcher) wake() {
	select {
	case w.added <- struct{}{}:
	default:
	}
}

func (w *watcher) release(job uint64) {
	w.mu.Lock()
	defer w.mu.Unlock()
	if done, known := w.waiting[job]; known {
		close(done)
		delete(w.waiting, job)
	}
}

func (w *watcher) releaseAll() {
	w.mu.Lock()
	defer w.mu.Unlock()
	for job, done := range w.waiting {
		close(done)
		delete(w.waiting, job)
	}
	w.unchecked = nil
}

func (w *watcher) follow() {
	retry := firstRetry
	for w.ctx.Err() == nil {
		if w.receive() {
			retry = firstRetry
		}
		w.pause(retry)
		retry = min(2*retry, lastRetry)
	}
}

func (w *watcher) receive() bool {
	stream, err := w.api.Events(w.ctx, &grusmiv1.EventsRequest{})
	if err != nil {
		return false
	}
	defer w.disconnect()
	subscribed := false
	for {
		message, err := stream.Recv()
		if err != nil {
			return subscribed
		}
		switch message.Event.(type) {
		case *grusmiv1.JobEvent_Subscribed:
			subscribed = true
			w.connect()
		case *grusmiv1.JobEvent_Finished:
			w.release(message.Job)
		}
	}
}

func (w *watcher) connect() {
	w.mu.Lock()
	defer w.mu.Unlock()
	w.subscribed = true
	w.unchecked = w.unchecked[:0]
	for job := range w.waiting {
		w.unchecked = append(w.unchecked, job)
	}
	w.wake()
}

func (w *watcher) disconnect() {
	w.mu.Lock()
	defer w.mu.Unlock()
	w.subscribed = false
}

func (w *watcher) check() {
	for w.ctx.Err() == nil {
		job, ready := w.next()
		if !ready {
			select {
			case <-w.added:
			case <-w.ctx.Done():
			}
			continue
		}
		reply, err := w.api.Status(w.ctx, &grusmiv1.StatusRequest{Job: job})
		switch {
		case status.Code(err) == codes.NotFound:
			w.release(job)
		case err != nil:
			w.again(job)
			w.pause(firstRetry)
		case ended(reply):
			w.release(job)
		}
	}
}

func ended(reply *grusmiv1.StatusReply) bool {
	switch reply.State {
	case grusmiv1.JobState_JOB_STATE_DONE,
		grusmiv1.JobState_JOB_STATE_FAILED,
		grusmiv1.JobState_JOB_STATE_KILLED,
		grusmiv1.JobState_JOB_STATE_LOST:
		return true
	}
	return reply.Terminal
}

func (w *watcher) next() (uint64, bool) {
	w.mu.Lock()
	defer w.mu.Unlock()
	for w.subscribed && len(w.unchecked) > 0 {
		job := w.unchecked[0]
		w.unchecked = w.unchecked[1:]
		if _, known := w.waiting[job]; known {
			return job, true
		}
	}
	return 0, false
}

func (w *watcher) again(job uint64) {
	w.mu.Lock()
	defer w.mu.Unlock()
	w.unchecked = append(w.unchecked, job)
}

func (w *watcher) pause(wait time.Duration) {
	select {
	case <-time.After(wait):
	case <-w.ctx.Done():
	}
}
