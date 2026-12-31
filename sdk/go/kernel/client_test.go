package kernel_test

import (
	"context"
	"encoding/json"
	"errors"
	"math"
	"net"
	"path/filepath"
	"reflect"
	"regexp"
	"slices"
	"strings"
	"testing"

	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"
	"google.golang.org/protobuf/proto"

	"github.com/grusmi/grusmi/sdk/go/grusmiv1"
	"github.com/grusmi/grusmi/sdk/go/kernel"
)

type fakeKernel struct {
	grusmiv1.UnimplementedKernelServer
	describe func(*grusmiv1.DescribeRequest) (*grusmiv1.DescribeReply, error)
	run      func(*grusmiv1.LaunchRequest) (*grusmiv1.JobResult, error)
	launch   func(*grusmiv1.LaunchRequest) (*grusmiv1.LaunchReply, error)
	wait     func(*grusmiv1.WaitRequest) (*grusmiv1.JobResult, error)
	cancel   func(*grusmiv1.CancelRequest) (*grusmiv1.CancelReply, error)
	status   func(*grusmiv1.StatusRequest) (*grusmiv1.StatusReply, error)
	events   func(*grusmiv1.EventsRequest, eventStream) error
}

type eventStream = grpc.ServerStreamingServer[grusmiv1.JobEvent]

func (f *fakeKernel) Describe(_ context.Context, in *grusmiv1.DescribeRequest) (*grusmiv1.DescribeReply, error) {
	return f.describe(in)
}

func (f *fakeKernel) Run(_ context.Context, in *grusmiv1.LaunchRequest) (*grusmiv1.JobResult, error) {
	return f.run(in)
}

func (f *fakeKernel) Launch(_ context.Context, in *grusmiv1.LaunchRequest) (*grusmiv1.LaunchReply, error) {
	return f.launch(in)
}

func (f *fakeKernel) Wait(_ context.Context, in *grusmiv1.WaitRequest) (*grusmiv1.JobResult, error) {
	return f.wait(in)
}

func (f *fakeKernel) Cancel(_ context.Context, in *grusmiv1.CancelRequest) (*grusmiv1.CancelReply, error) {
	return f.cancel(in)
}

func (f *fakeKernel) Status(_ context.Context, in *grusmiv1.StatusRequest) (*grusmiv1.StatusReply, error) {
	return f.status(in)
}

func (f *fakeKernel) Events(in *grusmiv1.EventsRequest, stream eventStream) error {
	return f.events(in, stream)
}

func serve(t *testing.T, fake *fakeKernel) *kernel.Client {
	t.Helper()
	socket := filepath.Join(t.TempDir(), "api.sock")
	listener, err := net.Listen("unix", socket)
	if err != nil {
		t.Fatalf("listen: %v", err)
	}
	server := grpc.NewServer(grpc.MaxRecvMsgSize(math.MaxInt32))
	grusmiv1.RegisterKernelServer(server, fake)
	go func() { _ = server.Serve(listener) }()
	t.Cleanup(server.Stop)

	client, err := kernel.Dial(socket)
	if err != nil {
		t.Fatalf("dial: %v", err)
	}
	t.Cleanup(func() { _ = client.Close() })
	return client
}

func TestRunReturnsTheOutput(t *testing.T) {
	var seen *grusmiv1.LaunchRequest
	client := serve(t, &fakeKernel{run: func(in *grusmiv1.LaunchRequest) (*grusmiv1.JobResult, error) {
		seen = in
		return &grusmiv1.JobResult{Job: 7, State: grusmiv1.JobState_JOB_STATE_DONE, OutputJson: `"Hola Ana"`}, nil
	}})

	result, err := client.Run(context.Background(), kernel.Request{
		Program:   "hello",
		Digest:    "abc",
		Arguments: map[string]any{"who": "Ana"},
		RequestID: "retry-1",
	})

	if err != nil {
		t.Fatalf("run: %v", err)
	}
	if want := (kernel.Result{Job: 7, Output: json.RawMessage(`"Hola Ana"`)}); !reflect.DeepEqual(result, want) {
		t.Fatalf("result = %+v, want %+v", result, want)
	}
	want := &grusmiv1.LaunchRequest{
		Program:       "hello",
		Digest:        "abc",
		ArgumentsJson: map[string]string{"who": `"Ana"`},
		RequestId:     "retry-1",
	}
	if !proto.Equal(seen, want) {
		t.Fatalf("server saw %v, want %v", seen, want)
	}
}

func TestFailedProgramIsProgramError(t *testing.T) {
	client := serve(t, &fakeKernel{run: func(*grusmiv1.LaunchRequest) (*grusmiv1.JobResult, error) {
		return &grusmiv1.JobResult{Job: 3, State: grusmiv1.JobState_JOB_STATE_FAILED, Failure: "line 4: no result"}, nil
	}})

	_, err := client.Run(context.Background(), kernel.Request{Program: "hello"})

	var failed *kernel.ProgramError
	if !errors.As(err, &failed) {
		t.Fatalf("error = %v, want a *kernel.ProgramError", err)
	}
	if failed.Job != 3 || failed.State != kernel.StateFailed || failed.Failure.Unverified() != "line 4: no result" {
		t.Fatalf("program error = %+v", failed)
	}
	if !strings.Contains(err.Error(), "line 4: no result") {
		t.Fatalf("message %q does not carry the failure", err.Error())
	}
}

func TestStatusCodesMapToSentinelErrors(t *testing.T) {
	cases := []struct {
		code codes.Code
		want error
	}{
		{codes.NotFound, kernel.ErrNotFound},
		{codes.PermissionDenied, kernel.ErrPermissionDenied},
		{codes.FailedPrecondition, kernel.ErrChanged},
		{codes.InvalidArgument, kernel.ErrInvalidArgument},
		{codes.AlreadyExists, kernel.ErrAlreadyExists},
	}
	for _, tc := range cases {
		t.Run(tc.code.String(), func(t *testing.T) {
			client := serve(t, &fakeKernel{run: func(*grusmiv1.LaunchRequest) (*grusmiv1.JobResult, error) {
				return nil, status.Error(tc.code, "the daemon says no")
			}})

			_, err := client.Run(context.Background(), kernel.Request{Program: "hello"})

			if !errors.Is(err, tc.want) {
				t.Fatalf("error = %v, want %v", err, tc.want)
			}
			if !strings.Contains(err.Error(), "the daemon says no") {
				t.Fatalf("message %q lost the daemon text", err.Error())
			}
		})
	}
}

func TestEmptyRequestIDIsFilled(t *testing.T) {
	var ids []string
	client := serve(t, &fakeKernel{run: func(in *grusmiv1.LaunchRequest) (*grusmiv1.JobResult, error) {
		ids = append(ids, in.RequestId)
		return &grusmiv1.JobResult{State: grusmiv1.JobState_JOB_STATE_DONE}, nil
	}})

	for range 2 {
		if _, err := client.Run(context.Background(), kernel.Request{Program: "hello"}); err != nil {
			t.Fatalf("run: %v", err)
		}
	}

	shape := regexp.MustCompile(`^[0-9a-f]{32}$`)
	for _, id := range ids {
		if !shape.MatchString(id) {
			t.Fatalf("request id %q is not 16 random bytes in hex", id)
		}
	}
	if ids[0] == ids[1] {
		t.Fatalf("two calls share the request id %q", ids[0])
	}
}

func TestWithRequestIDMakesARetryReuseTheID(t *testing.T) {
	var ids []string
	client := serve(t, &fakeKernel{
		run: func(in *grusmiv1.LaunchRequest) (*grusmiv1.JobResult, error) {
			ids = append(ids, in.RequestId)
			return &grusmiv1.JobResult{State: grusmiv1.JobState_JOB_STATE_DONE}, nil
		},
		launch: func(in *grusmiv1.LaunchRequest) (*grusmiv1.LaunchReply, error) {
			ids = append(ids, in.RequestId)
			return &grusmiv1.LaunchReply{Job: 1}, nil
		},
	})
	request := kernel.Request{Program: "hello"}.With(kernel.WithRequestID("DVN-1"))

	if _, err := client.Run(context.Background(), request); err != nil {
		t.Fatalf("run: %v", err)
	}
	if _, err := client.Launch(context.Background(), request); err != nil {
		t.Fatalf("launch: %v", err)
	}

	if len(ids) != 2 || ids[0] != "DVN-1" || ids[1] != "DVN-1" {
		t.Fatalf("request ids = %v, want DVN-1 twice", ids)
	}
}

func TestPublicInputsTravelWithTheRequest(t *testing.T) {
	var seen [][]string
	client := serve(t, &fakeKernel{run: func(in *grusmiv1.LaunchRequest) (*grusmiv1.JobResult, error) {
		seen = append(seen, in.Public)
		return &grusmiv1.JobResult{State: grusmiv1.JobState_JOB_STATE_DONE}, nil
	}})

	if _, err := client.Run(context.Background(), kernel.Request{Program: "fetcher", Public: []string{"url"}}); err != nil {
		t.Fatalf("run: %v", err)
	}
	withOption := kernel.Request{Program: "fetcher"}.With(kernel.WithPublic("url", "page"))
	if _, err := client.Run(context.Background(), withOption); err != nil {
		t.Fatalf("run: %v", err)
	}

	if len(seen) != 2 || !slices.Equal(seen[0], []string{"url"}) || !slices.Equal(seen[1], []string{"url", "page"}) {
		t.Fatalf("public names = %v", seen)
	}
}

func TestConfidentialInputsTravelWithTheRequest(t *testing.T) {
	var seen [][]string
	client := serve(t, &fakeKernel{run: func(in *grusmiv1.LaunchRequest) (*grusmiv1.JobResult, error) {
		seen = append(seen, in.Confidential)
		return &grusmiv1.JobResult{State: grusmiv1.JobState_JOB_STATE_DONE}, nil
	}})

	if _, err := client.Run(context.Background(), kernel.Request{Program: "fetcher", Confidential: []string{"url"}}); err != nil {
		t.Fatalf("run: %v", err)
	}
	withOption := kernel.Request{Program: "fetcher"}.With(kernel.WithConfidential("url", "page"))
	if _, err := client.Run(context.Background(), withOption); err != nil {
		t.Fatalf("run: %v", err)
	}

	if len(seen) != 2 || !slices.Equal(seen[0], []string{"url"}) || !slices.Equal(seen[1], []string{"url", "page"}) {
		t.Fatalf("confidential names = %v", seen)
	}
}

func TestDialMissingSocket(t *testing.T) {
	socket := filepath.Join(t.TempDir(), "missing.sock")

	client, err := kernel.Dial(socket)
	if err != nil {
		t.Fatalf("dial must not touch the socket: %v", err)
	}
	t.Cleanup(func() { _ = client.Close() })
	_, err = client.Run(context.Background(), kernel.Request{Program: "hello"})

	if err == nil {
		t.Fatal("run against a missing socket succeeded")
	}
	if !strings.Contains(err.Error(), socket) {
		t.Fatalf("error %q does not name %s", err.Error(), socket)
	}
}

func TestDefaultSocketUsesXDGRuntimeDir(t *testing.T) {
	t.Setenv("GRUSMI_API_SOCKET", "")
	t.Cleanup(kernel.SetSystemSocket("/nonexistent/grusmi-api.sock"))
	t.Setenv("XDG_RUNTIME_DIR", "/run/user/1000")

	if got, want := kernel.DefaultSocket(), "/run/user/1000/grusmi/grusmi-api.sock"; got != want {
		t.Fatalf("socket = %q, want %q", got, want)
	}
}

func TestDefaultSocketFallsBackToTheDataDirectory(t *testing.T) {
	t.Setenv("GRUSMI_API_SOCKET", "")
	t.Cleanup(kernel.SetSystemSocket("/nonexistent/grusmi-api.sock"))
	t.Setenv("XDG_RUNTIME_DIR", "")
	t.Setenv("XDG_DATA_HOME", "/data")
	if got, want := kernel.DefaultSocket(), "/data/grusmi/grusmi-api.sock"; got != want {
		t.Fatalf("socket = %q, want %q", got, want)
	}

	t.Setenv("XDG_DATA_HOME", "")
	t.Setenv("HOME", "/home/ana")
	if got, want := kernel.DefaultSocket(), "/home/ana/.local/share/grusmi/grusmi-api.sock"; got != want {
		t.Fatalf("socket = %q, want %q", got, want)
	}
}

func TestLaunchWaitCancelStatusAndDescribe(t *testing.T) {
	client := serve(t, &fakeKernel{
		describe: func(in *grusmiv1.DescribeRequest) (*grusmiv1.DescribeReply, error) {
			return &grusmiv1.DescribeReply{
				Program:     in.Program,
				Digest:      "abc",
				Can:         []string{"fs.read"},
				Permissions: []*grusmiv1.Permission{{Can: "fs.read", Lines: []uint32{4, 9}, Repeats: []uint32{9}}},
				Actions:     []*grusmiv1.Action{{Class: "emit", Can: "mail.send", Destinations: []string{"team@example.com"}, Lines: []uint32{6}, Repeats: []uint32{6}}},
				Flows: []*grusmiv1.DataFlow{{
					Source: "reports/", Destination: "team@example.com", Confidential: true, Untrusted: true,
					Shares: []string{"Share reports/ with team@example.com"}, Lines: []uint32{6}, Repeats: []uint32{6},
				}},
				Models: []*grusmiv1.ModelStep{{Line: 5, Tools: []string{"fs.read"}, CanSend: true, Repeats: true, Agent: &grusmiv1.Agent{
					Resources: []*grusmiv1.Resource{{Place: "mail", Modes: []string{"send"}, Destinations: []string{"team@example.com"}}},
					Actions:   proto.Uint32(20),
					Messages:  proto.Uint32(2),
					SendsTo:   []string{"team@example.com"},
				}}},
				Sending:          []*grusmiv1.Sending{{Line: 4, To: []string{"team@example.com"}, Most: 20}},
				Inputs:           []*grusmiv1.ProgramInput{{Name: "who", Description: "a person", SchemaJson: `{"type":"string"}`, Public: true}},
				OutputSchemaJson: `{"type":"integer"}`,
				UnusedShares:     []string{"Share who with a.com"},
			}, nil
		},
		launch: func(*grusmiv1.LaunchRequest) (*grusmiv1.LaunchReply, error) {
			return &grusmiv1.LaunchReply{Job: 9}, nil
		},
		wait: func(in *grusmiv1.WaitRequest) (*grusmiv1.JobResult, error) {
			return &grusmiv1.JobResult{Job: in.Job, State: grusmiv1.JobState_JOB_STATE_DONE, OutputJson: `"done"`}, nil
		},
		cancel: func(*grusmiv1.CancelRequest) (*grusmiv1.CancelReply, error) {
			return &grusmiv1.CancelReply{}, nil
		},
		status: func(in *grusmiv1.StatusRequest) (*grusmiv1.StatusReply, error) {
			return &grusmiv1.StatusReply{Job: in.Job, State: grusmiv1.JobState_JOB_STATE_DONE}, nil
		},
	})
	ctx := context.Background()

	description, err := client.Describe(ctx, "hello")
	if err != nil {
		t.Fatalf("describe: %v", err)
	}
	wantDescription := kernel.Description{
		Program:     "hello",
		Digest:      "abc",
		Can:         []string{"fs.read"},
		Permissions: []kernel.Permission{{Can: "fs.read", Lines: []uint32{4, 9}, Repeats: []uint32{9}}},
		Actions:     []kernel.Action{{Class: "emit", Can: "mail.send", Destinations: []string{"team@example.com"}, Lines: []uint32{6}, Repeats: []uint32{6}}},
		Flows: []kernel.DataFlow{{
			Source: "reports/", Destination: "team@example.com", Confidential: true, Untrusted: true,
			Shares: []string{"Share reports/ with team@example.com"}, Lines: []uint32{6}, Repeats: []uint32{6},
		}},
		Models: []kernel.ModelStep{{Line: 5, Tools: []string{"fs.read"}, CanSend: true, Repeats: true, Agent: &kernel.Agent{
			Resources: []kernel.Resource{{Place: "mail", Modes: []string{"send"}, Destinations: []string{"team@example.com"}}},
			Actions:   20,
			Messages:  2,
			SendsTo:   []string{"team@example.com"},
		}}},
		Sending:      []kernel.Sending{{Line: 4, To: []string{"team@example.com"}, Most: 20}},
		Inputs:       []kernel.Input{{Name: "who", Description: "a person", Schema: json.RawMessage(`{"type":"string"}`), Public: true}},
		Output:       json.RawMessage(`{"type":"integer"}`),
		UnusedShares: []string{"Share who with a.com"},
	}
	if !reflect.DeepEqual(description, wantDescription) {
		t.Fatalf("description = %+v, want %+v", description, wantDescription)
	}
	job, err := client.Launch(ctx, kernel.Request{Program: "hello"})
	if err != nil || job != 9 {
		t.Fatalf("launch = %d, %v", job, err)
	}
	result, err := client.Wait(ctx, job)
	if err != nil || !reflect.DeepEqual(result, kernel.Result{Job: 9, Output: json.RawMessage(`"done"`)}) {
		t.Fatalf("wait = %+v, %v", result, err)
	}
	if err := client.Cancel(ctx, job); err != nil {
		t.Fatalf("cancel: %v", err)
	}
	state, err := client.Status(ctx, job)
	if err != nil || state != kernel.StateDone {
		t.Fatalf("status = %q, %v", state, err)
	}
}

func finished(result *grusmiv1.JobResult) *fakeKernel {
	return &fakeKernel{run: func(*grusmiv1.LaunchRequest) (*grusmiv1.JobResult, error) {
		return result, nil
	}}
}

func TestLaunchEncodesTypedArguments(t *testing.T) {
	var seen map[string]string
	client := serve(t, &fakeKernel{launch: func(in *grusmiv1.LaunchRequest) (*grusmiv1.LaunchReply, error) {
		seen = in.ArgumentsJson
		return &grusmiv1.LaunchReply{Job: 4}, nil
	}})

	job, err := client.Launch(context.Background(), kernel.Request{Program: "typed", Arguments: map[string]any{
		"text":   "4",
		"whole":  int64(math.MaxInt64),
		"number": 0.5,
		"flag":   true,
		"list":   []string{"a", "b"},
		"record": struct {
			Cause string `json:"cause"`
		}{"x"},
	}})

	if err != nil || job != 4 {
		t.Fatalf("launch = %d, %v", job, err)
	}
	want := map[string]string{
		"text":   `"4"`,
		"whole":  "9223372036854775807",
		"number": "0.5",
		"flag":   "true",
		"list":   `["a","b"]`,
		"record": `{"cause":"x"}`,
	}
	if !reflect.DeepEqual(seen, want) {
		t.Fatalf("arguments = %v, want %v", seen, want)
	}
}

func TestAnArgumentThatIsNotJSONNamesItsInput(t *testing.T) {
	client := serve(t, &fakeKernel{})

	_, err := client.Launch(context.Background(), kernel.Request{Arguments: map[string]any{"level": math.NaN()}})

	if !errors.Is(err, kernel.ErrInvalidArgument) || !strings.Contains(err.Error(), `"level"`) {
		t.Fatalf("error = %v, want an invalid argument that names level", err)
	}
}

func TestProgramErrorMatchesBlockedAndLost(t *testing.T) {
	block := &grusmiv1.Block{Operation: "fs.write", Target: "note.txt", Cause: grusmiv1.BlockCause_BLOCK_CAUSE_SCOPE}
	cases := []struct {
		name          string
		reply         *grusmiv1.JobResult
		state         kernel.State
		blocked, lost bool
	}{
		{"failed", &grusmiv1.JobResult{State: grusmiv1.JobState_JOB_STATE_FAILED}, kernel.StateFailed, false, false},
		{"killed", &grusmiv1.JobResult{State: grusmiv1.JobState_JOB_STATE_KILLED}, kernel.StateKilled, false, false},
		{"lost", &grusmiv1.JobResult{State: grusmiv1.JobState_JOB_STATE_LOST}, kernel.StateLost, false, true},
		{"blocked", &grusmiv1.JobResult{State: grusmiv1.JobState_JOB_STATE_FAILED, Blocked: []*grusmiv1.Block{block}}, kernel.StateFailed, true, false},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			client := serve(t, finished(tc.reply))

			_, err := client.Run(context.Background(), kernel.Request{Program: "hello"})

			var failed *kernel.ProgramError
			if !errors.As(err, &failed) || failed.State != tc.state {
				t.Fatalf("error = %#v, want state %s", err, tc.state)
			}
			if errors.Is(err, kernel.ErrBlocked) != tc.blocked || errors.Is(err, kernel.ErrLost) != tc.lost {
				t.Fatalf("blocked = %v, lost = %v", errors.Is(err, kernel.ErrBlocked), errors.Is(err, kernel.ErrLost))
			}
			if !strings.Contains(err.Error(), string(tc.state)) {
				t.Fatalf("message %q does not name the state", err.Error())
			}
			if tc.blocked {
				got := failed.Blocked[0]
				if got.Operation != "fs.write" || got.Target.Unverified() != "note.txt" || got.Cause != kernel.CauseScope {
					t.Fatalf("blocked = %+v", failed.Blocked)
				}
			}
		})
	}
}

func TestAnUnknownStateIsAnError(t *testing.T) {
	client := serve(t, &fakeKernel{
		run: func(*grusmiv1.LaunchRequest) (*grusmiv1.JobResult, error) {
			return &grusmiv1.JobResult{Job: 5, State: 42}, nil
		},
		status: func(*grusmiv1.StatusRequest) (*grusmiv1.StatusReply, error) {
			return &grusmiv1.StatusReply{Job: 5, State: 42}, nil
		},
	})

	_, ran := client.Run(context.Background(), kernel.Request{Program: "hello"})
	_, asked := client.Status(context.Background(), 5)

	for _, err := range []error{ran, asked} {
		if err == nil || !strings.Contains(err.Error(), "42") {
			t.Fatalf("error = %v, want one that names the state 42", err)
		}
		var failed *kernel.ProgramError
		if errors.As(err, &failed) {
			t.Fatalf("an unknown state was reported as a failed program: %v", err)
		}
	}
}

func TestAnUnknownCauseKeepsTheBlock(t *testing.T) {
	client := serve(t, finished(&grusmiv1.JobResult{
		State:   grusmiv1.JobState_JOB_STATE_FAILED,
		Blocked: []*grusmiv1.Block{{Operation: "fs.write", Cause: 42}},
	}))

	_, err := client.Run(context.Background(), kernel.Request{Program: "hello"})

	var failed *kernel.ProgramError
	if !errors.As(err, &failed) || len(failed.Blocked) != 1 || failed.Blocked[0].Cause != "42" {
		t.Fatalf("error = %#v, want the block with the cause 42", err)
	}
}

const messageLimit = 16 << 20

func TestAnOutputUpToTheMessageLimitArrives(t *testing.T) {
	long := `"` + strings.Repeat("x", messageLimit-1024) + `"`
	client := serve(t, finished(&grusmiv1.JobResult{Job: 7, State: grusmiv1.JobState_JOB_STATE_DONE, OutputJson: long}))

	result, err := client.Run(context.Background(), kernel.Request{Program: "hello"})

	if err != nil || len(result.Output) != len(long) {
		t.Fatalf("the output has %d bytes of %d: %v", len(result.Output), len(long), err)
	}
}

func TestAnOutputOverTheMessageLimitIsTooLarge(t *testing.T) {
	refusal := "the result of job 7 takes 20000000 bytes and a message carries at most 16777216"
	for name, answer := range map[string]func() (*grusmiv1.JobResult, error){
		"refused by the daemon": func() (*grusmiv1.JobResult, error) {
			return nil, status.Error(codes.ResourceExhausted, refusal)
		},
		"sent anyway": func() (*grusmiv1.JobResult, error) {
			return done(7, strings.Repeat("x", messageLimit)), nil
		},
	} {
		t.Run(name, func(t *testing.T) {
			client := serve(t, &fakeKernel{
				run:    func(*grusmiv1.LaunchRequest) (*grusmiv1.JobResult, error) { return answer() },
				launch: launching(7),
				wait:   func(*grusmiv1.WaitRequest) (*grusmiv1.JobResult, error) { return answer() },
			})

			_, ran := client.Run(context.Background(), kernel.Request{Program: "hello"})
			_, waited := launchJob(t, client).Wait(context.Background())

			for _, err := range []error{ran, waited} {
				if !errors.Is(err, kernel.ErrTooLarge) || strings.Contains(err.Error(), "rpc error") {
					t.Fatalf("error = %v, want ErrTooLarge in plain words", err)
				}
			}
			if name == "refused by the daemon" && !strings.Contains(waited.Error(), refusal) {
				t.Fatalf("error = %v, want the size and the limit", waited)
			}
		})
	}
}

func TestAnArgumentOverTheMessageLimitIsNotSent(t *testing.T) {
	client := serve(t, &fakeKernel{launch: func(*grusmiv1.LaunchRequest) (*grusmiv1.LaunchReply, error) {
		t.Error("the request was sent")
		return &grusmiv1.LaunchReply{Job: 7}, nil
	}})
	request := kernel.Request{Program: "hello", Arguments: map[string]any{"who": strings.Repeat("x", messageLimit)}}

	_, err := client.Launch(context.Background(), request)

	if !errors.Is(err, kernel.ErrTooLarge) {
		t.Fatalf("error = %v, want ErrTooLarge", err)
	}
}

func TestADeadlineTheDaemonNoticedFirstIsADeadline(t *testing.T) {
	client := serve(t, &fakeKernel{wait: func(*grusmiv1.WaitRequest) (*grusmiv1.JobResult, error) {
		return nil, status.Error(codes.DeadlineExceeded, "stream terminated by RST_STREAM")
	}})

	_, err := client.Wait(context.Background(), 7)

	if !errors.Is(err, context.DeadlineExceeded) {
		t.Fatalf("error = %v, want a deadline", err)
	}
}
