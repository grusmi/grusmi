package kernel

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"net"
	"os"
	"path/filepath"
	"strconv"
	"sync"
	"time"

	"google.golang.org/grpc"
	"google.golang.org/grpc/backoff"
	"google.golang.org/grpc/credentials/insecure"

	"github.com/grusmi/grusmi/sdk/go/grusmiv1"
)

const (
	socketName      = "grusmi-api.sock"
	socketWait      = time.Second
	maxMessageBytes = 16 * 1024 * 1024
)

var systemSocket = "/run/grusmi/" + socketName

type State string

const (
	StateRunning State = "running"
	StateDone    State = "done"
	StateFailed  State = "failed"
	StateKilled  State = "killed"
	StateLost    State = "lost"
)

type BlockCause string

const (
	CauseScope  BlockCause = "scope"
	CauseLeak   BlockCause = "leak"
	CausePolicy BlockCause = "policy"
	CauseGrant  BlockCause = "grant"
)

type Block struct {
	Operation string
	Target    Untrusted
	Cause     BlockCause
}

type Request struct {
	Program      string
	Digest       string
	Arguments    map[string]any
	RequestID    string
	Public       []string
	Confidential []string
}

type Result struct {
	Job    uint64
	Output json.RawMessage
}

type Input struct {
	Name        string
	Description string
	Schema      json.RawMessage
	Public      bool
}

type Permission struct {
	Can     string
	Lines   []uint32
	Repeats []uint32
}

type Action struct {
	Class        string
	Can          string
	Destinations []string
	Lines        []uint32
	Repeats      []uint32
}

type DataFlow struct {
	Source       string
	Destination  string
	Confidential bool
	Untrusted    bool
	Shares       []string
	Lines        []uint32
	Repeats      []uint32
}

type Resource struct {
	Place        string
	Modes        []string
	Destinations []string
}

type Agent struct {
	Resources []Resource
	Actions   uint32
	Minutes   uint32
	Messages  uint32
	SendsTo   []string
}

type ModelStep struct {
	Line    uint32
	Tools   []string
	CanSend bool
	Agent   *Agent
	Repeats bool
}

type Sending struct {
	Line uint32
	To   []string
	Most uint32
}

type Description struct {
	Program      string
	Digest       string
	Can          []string
	Permissions  []Permission
	Actions      []Action
	Flows        []DataFlow
	Models       []ModelStep
	Sending      []Sending
	Inputs       []Input
	Output       json.RawMessage
	UnusedShares []string
}

type Client struct {
	socket  string
	api     grusmiv1.KernelClient
	ctx     context.Context
	close   func() error
	watcher *watcher
}

func DefaultSocket() string {
	if named := os.Getenv("GRUSMI_API_SOCKET"); named != "" {
		return named
	}
	user := userSocket()
	if user == "" {
		return systemSocket
	}
	if isFound(user) {
		return user
	}
	if _, err := os.Stat(systemSocket); err == nil {
		return systemSocket
	}
	return user
}

func isFound(socket string) bool {
	conn, err := net.DialTimeout("unix", socket, socketWait)
	if err != nil {
		return errors.Is(err, os.ErrPermission)
	}
	_ = conn.Close()
	return true
}

func userSocket() string {
	for _, place := range []struct{ variable, folder string }{
		{"XDG_RUNTIME_DIR", ""},
		{"XDG_DATA_HOME", ""},
		{"HOME", filepath.Join(".local", "share")},
	} {
		if base := os.Getenv(place.variable); filepath.IsAbs(base) {
			return filepath.Join(base, place.folder, "grusmi", socketName)
		}
	}
	return ""
}

func Dial(socket string) (*Client, error) {
	if socket == "" {
		socket = DefaultSocket()
	}
	if !filepath.IsAbs(socket) {
		return nil, fmt.Errorf("kernel: the path of the socket %q is not absolute", socket)
	}
	dialer := func(ctx context.Context, _ string) (net.Conn, error) {
		var d net.Dialer
		conn, err := d.DialContext(ctx, "unix", socket)
		if err != nil {
			return nil, fmt.Errorf("cannot reach the kernel socket %s: %w", socket, err)
		}
		return conn, nil
	}
	conn, err := grpc.NewClient(
		"passthrough:///grusmi",
		grpc.WithContextDialer(dialer),
		grpc.WithTransportCredentials(insecure.NewCredentials()),
		grpc.WithDefaultCallOptions(
			grpc.MaxCallRecvMsgSize(maxMessageBytes),
			grpc.MaxCallSendMsgSize(maxMessageBytes),
		),
		grpc.WithConnectParams(grpc.ConnectParams{
			Backoff: backoff.Config{
				BaseDelay:  firstRetry,
				Multiplier: 2,
				Jitter:     0.2,
				MaxDelay:   lastRetry,
			},
			MinConnectTimeout: 5 * time.Second,
		}),
	)
	if err != nil {
		return nil, fmt.Errorf("kernel %s: %w", socket, err)
	}
	ctx, cancel := context.WithCancel(context.Background())
	api := grusmiv1.NewKernelClient(conn)
	watcher := newWatcher(ctx, api)
	shut := sync.OnceValue(func() error {
		cancel()
		err := conn.Close()
		watcher.releaseAll()
		return err
	})
	return &Client{socket: socket, api: api, ctx: ctx, close: shut, watcher: watcher}, nil
}

func (c *Client) Close() error {
	return c.close()
}

func (c *Client) Describe(ctx context.Context, program string) (Description, error) {
	reply, err := c.api.Describe(ctx, &grusmiv1.DescribeRequest{Program: program})
	if err != nil {
		return Description{}, c.translate(ctx, err)
	}
	description := Description{
		Program:      reply.Program,
		Digest:       reply.Digest,
		Can:          reply.Can,
		Output:       json.RawMessage(reply.OutputSchemaJson),
		UnusedShares: reply.UnusedShares,
	}
	for _, permission := range reply.Permissions {
		description.Permissions = append(description.Permissions, Permission{Can: permission.Can, Lines: permission.Lines, Repeats: permission.Repeats})
	}
	for _, action := range reply.Actions {
		description.Actions = append(description.Actions, Action{
			Class:        action.Class,
			Can:          action.Can,
			Destinations: action.Destinations,
			Lines:        action.Lines,
			Repeats:      action.Repeats,
		})
	}
	for _, flow := range reply.Flows {
		description.Flows = append(description.Flows, DataFlow{
			Source:       flow.Source,
			Destination:  flow.Destination,
			Confidential: flow.Confidential,
			Untrusted:    flow.Untrusted,
			Shares:       flow.Shares,
			Lines:        flow.Lines,
			Repeats:      flow.Repeats,
		})
	}
	for _, model := range reply.Models {
		description.Models = append(description.Models, ModelStep{
			Line:    model.Line,
			Tools:   model.Tools,
			CanSend: model.CanSend,
			Agent:   agentOf(model.Agent),
			Repeats: model.Repeats,
		})
	}
	for _, sending := range reply.Sending {
		description.Sending = append(description.Sending, Sending{Line: sending.Line, To: sending.To, Most: sending.Most})
	}
	for _, input := range reply.Inputs {
		description.Inputs = append(description.Inputs, Input{
			Name:        input.Name,
			Description: input.Description,
			Schema:      json.RawMessage(input.SchemaJson),
			Public:      input.Public,
		})
	}
	return description, nil
}

func (c *Client) Run(ctx context.Context, request Request) (Result, error) {
	in, err := wire(request)
	if err != nil {
		return Result{}, err
	}
	reply, err := c.api.Run(ctx, in)
	if err != nil {
		return Result{}, c.translateResult(ctx, err)
	}
	return c.outcome(reply)
}

func (c *Client) Launch(ctx context.Context, request Request) (uint64, error) {
	in, err := wire(request)
	if err != nil {
		return 0, err
	}
	reply, err := c.api.Launch(ctx, in)
	if err != nil {
		return 0, c.translateResult(ctx, err)
	}
	return reply.Job, nil
}

func (c *Client) Wait(ctx context.Context, job uint64) (Result, error) {
	reply, err := c.api.Wait(ctx, &grusmiv1.WaitRequest{Job: job})
	if err != nil {
		return Result{}, c.translateResult(ctx, err)
	}
	return c.outcome(reply)
}

func (c *Client) Cancel(ctx context.Context, job uint64) error {
	_, err := c.api.Cancel(ctx, &grusmiv1.CancelRequest{Job: job})
	return c.translate(ctx, err)
}

func (c *Client) Status(ctx context.Context, job uint64) (State, error) {
	reply, err := c.api.Status(ctx, &grusmiv1.StatusRequest{Job: job})
	if err != nil {
		return "", c.translate(ctx, err)
	}
	return c.state(reply.State)
}

func (c *Client) state(state grusmiv1.JobState) (State, error) {
	switch state {
	case grusmiv1.JobState_JOB_STATE_RUNNING:
		return StateRunning, nil
	case grusmiv1.JobState_JOB_STATE_DONE:
		return StateDone, nil
	case grusmiv1.JobState_JOB_STATE_FAILED:
		return StateFailed, nil
	case grusmiv1.JobState_JOB_STATE_KILLED:
		return StateKilled, nil
	case grusmiv1.JobState_JOB_STATE_LOST:
		return StateLost, nil
	}
	return "", fmt.Errorf("kernel %s: unknown job state %v", c.socket, state)
}

func wire(request Request) (*grusmiv1.LaunchRequest, error) {
	if request.RequestID == "" {
		request.RequestID = newRequestID()
	}
	arguments := make(map[string]string, len(request.Arguments))
	for name, value := range request.Arguments {
		encoded, err := json.Marshal(value)
		if err != nil {
			return nil, fmt.Errorf("%w: input %q cannot be encoded as json: %w", ErrInvalidArgument, name, err)
		}
		arguments[name] = string(encoded)
	}
	return &grusmiv1.LaunchRequest{
		Program:       request.Program,
		Digest:        request.Digest,
		ArgumentsJson: arguments,
		RequestId:     request.RequestID,
		Public:        request.Public,
		Confidential:  request.Confidential,
	}, nil
}

func (c *Client) outcome(reply *grusmiv1.JobResult) (Result, error) {
	state, err := c.state(reply.State)
	switch {
	case err != nil:
		return Result{}, err
	case state == StateRunning:
		return Result{}, fmt.Errorf("kernel %s: job %d has a result and is still running", c.socket, reply.Job)
	case state != StateDone:
		return Result{}, &ProgramError{
			Job:     reply.Job,
			State:   state,
			Failure: newUntrusted(reply.Failure),
			Blocked: blocksOf(reply.Blocked),
		}
	}
	return Result{Job: reply.Job, Output: json.RawMessage(reply.OutputJson)}, nil
}

func blocksOf(blocks []*grusmiv1.Block) []Block {
	var found []Block
	for _, block := range blocks {
		found = append(found, blockOf(block))
	}
	return found
}

func agentOf(agent *grusmiv1.Agent) *Agent {
	if agent == nil {
		return nil
	}
	resources := make([]Resource, 0, len(agent.Resources))
	for _, resource := range agent.Resources {
		resources = append(resources, Resource{Place: resource.Place, Modes: resource.Modes, Destinations: resource.Destinations})
	}
	return &Agent{
		Resources: resources,
		Actions:   agent.GetActions(),
		Minutes:   agent.GetMinutes(),
		Messages:  agent.GetMessages(),
		SendsTo:   agent.SendsTo,
	}
}

func blockOf(block *grusmiv1.Block) Block {
	return Block{
		Operation: block.GetOperation(),
		Target:    newUntrusted(block.GetTarget()),
		Cause:     causeOf(block.GetCause()),
	}
}

func causeOf(cause grusmiv1.BlockCause) BlockCause {
	switch cause {
	case grusmiv1.BlockCause_BLOCK_CAUSE_SCOPE:
		return CauseScope
	case grusmiv1.BlockCause_BLOCK_CAUSE_LEAK:
		return CauseLeak
	case grusmiv1.BlockCause_BLOCK_CAUSE_POLICY:
		return CausePolicy
	case grusmiv1.BlockCause_BLOCK_CAUSE_GRANT:
		return CauseGrant
	}
	return BlockCause(strconv.Itoa(int(cause)))
}

func newRequestID() string {
	var raw [16]byte
	if _, err := rand.Read(raw[:]); err != nil {
		panic(err)
	}
	return hex.EncodeToString(raw[:])
}
