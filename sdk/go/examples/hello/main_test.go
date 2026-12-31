package main

import (
	"bytes"
	"context"
	"encoding/json"
	"net"
	"path/filepath"
	"strings"
	"testing"

	"google.golang.org/grpc"

	"github.com/grusmi/grusmi/sdk/go/examples/hello/hello"
	"github.com/grusmi/grusmi/sdk/go/grusmiv1"
	"github.com/grusmi/grusmi/sdk/go/kernel"
)

type greeter struct {
	grusmiv1.UnimplementedKernelServer
	seen     *grusmiv1.LaunchRequest
	greeting string
}

func (g *greeter) Launch(_ context.Context, in *grusmiv1.LaunchRequest) (*grusmiv1.LaunchReply, error) {
	g.seen = in
	var who string
	if err := json.Unmarshal([]byte(in.ArgumentsJson["who"]), &who); err != nil {
		return nil, err
	}
	g.greeting = "Hola " + who
	return &grusmiv1.LaunchReply{Job: 1}, nil
}

func (g *greeter) Wait(_ context.Context, in *grusmiv1.WaitRequest) (*grusmiv1.JobResult, error) {
	output, err := json.Marshal(g.greeting)
	if err != nil {
		return nil, err
	}
	return &grusmiv1.JobResult{Job: in.Job, State: grusmiv1.JobState_JOB_STATE_DONE, OutputJson: string(output)}, nil
}

func dial(t *testing.T, fake *greeter) *kernel.Client {
	t.Helper()
	socket := filepath.Join(t.TempDir(), "api.sock")
	listener, err := net.Listen("unix", socket)
	if err != nil {
		t.Fatalf("listen: %v", err)
	}
	server := grpc.NewServer()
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

func TestGreetCallsTheStubWithTheArgument(t *testing.T) {
	fake := &greeter{}
	var out bytes.Buffer

	err := greet(context.Background(), dial(t, fake), []string{"Ana"}, &out)

	if err != nil {
		t.Fatalf("greet: %v", err)
	}
	if got, want := out.String(), "\"Hola Ana\"\n"; got != want {
		t.Fatalf("output = %q, want %q", got, want)
	}
	if fake.seen.Program != hello.Program || fake.seen.Digest != hello.Digest {
		t.Fatalf("the call did not carry the stub identity: %v", fake.seen)
	}
}

func TestStubOptionsSetTheRequestID(t *testing.T) {
	fake := &greeter{}

	_, err := hello.Run(context.Background(), dial(t, fake), hello.Input{Who: "Ana"}, kernel.WithRequestID("greet-ana"))

	if err != nil {
		t.Fatalf("run: %v", err)
	}
	if fake.seen.RequestId != "greet-ana" {
		t.Fatalf("request id = %q, want greet-ana", fake.seen.RequestId)
	}
}

func TestStubOptionsMarkInputsPublic(t *testing.T) {
	fake := &greeter{}

	_, err := hello.Run(context.Background(), dial(t, fake), hello.Input{Who: "Ana"}, kernel.WithPublic("who"))

	if err != nil {
		t.Fatalf("run: %v", err)
	}
	if len(fake.seen.Public) != 1 || fake.seen.Public[0] != "who" {
		t.Fatalf("public = %v, want [who]", fake.seen.Public)
	}
}

func TestGreetNeedsExactlyOneArgument(t *testing.T) {
	for _, args := range [][]string{{}, {"Ana", "Luis"}} {
		err := greet(context.Background(), nil, args, &bytes.Buffer{})

		if err == nil || !strings.Contains(err.Error(), "usage: hello <who>") {
			t.Fatalf("args %v gave %v", args, err)
		}
	}
}
