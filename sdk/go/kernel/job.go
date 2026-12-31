package kernel

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"iter"
	"sync"

	"github.com/grusmi/grusmi/sdk/go/grusmiv1"
)

type Job[T any] struct {
	client *Client
	id     uint64
	watch  sync.Once
	done   <-chan struct{}
}

func newJob[T any](c *Client, id uint64) *Job[T] {
	return &Job[T]{client: c, id: id}
}

func Launch[T any](ctx context.Context, c *Client, r Request) (*Job[T], error) {
	id, err := c.Launch(ctx, r)
	if err != nil {
		return nil, err
	}
	return newJob[T](c, id), nil
}

func Run[T any](ctx context.Context, c *Client, r Request) (T, error) {
	job, err := Launch[T](ctx, c, r)
	if err != nil {
		var none T
		return none, err
	}
	return job.Wait(ctx)
}

func Attach[T any](ctx context.Context, c *Client, program, digest string, id uint64) (*Job[T], error) {
	reply, err := c.api.Status(ctx, &grusmiv1.StatusRequest{Job: id})
	if err != nil {
		return nil, c.translate(ctx, err)
	}
	if reply.Program != program {
		return nil, fmt.Errorf("%w: job %d runs %q, not %q", ErrOtherProgram, id, reply.Program, program)
	}
	if reply.Digest != digest {
		return nil, fmt.Errorf("%w: job %d runs %q at digest %s, not %s", ErrChanged, id, program, reply.Digest, digest)
	}
	return newJob[T](c, id), nil
}

func (j *Job[T]) ID() uint64 {
	return j.id
}

func (j *Job[T]) Wait(ctx context.Context) (T, error) {
	var output T
	result, err := j.client.Wait(ctx, j.id)
	var failed *ProgramError
	switch {
	case errors.As(err, &failed):
		return output, err
	case err != nil:
		return output, fmt.Errorf("job %d: %w", j.id, err)
	}
	if err := json.Unmarshal(result.Output, &output); err != nil {
		var none T
		return none, fmt.Errorf("job %d: the output does not have the type of its program: %w", j.id, err)
	}
	return output, nil
}

func (j *Job[T]) Status(ctx context.Context) (State, error) {
	return j.client.Status(ctx, j.id)
}

func (j *Job[T]) Cancel(ctx context.Context) error {
	return j.client.Cancel(ctx, j.id)
}

func (j *Job[T]) Done() <-chan struct{} {
	j.watch.Do(func() { j.done = j.client.watcher.watch(j.id) })
	return j.done
}

func (j *Job[T]) Events(ctx context.Context) iter.Seq2[Event, error] {
	return j.client.events(ctx, j.id)
}
