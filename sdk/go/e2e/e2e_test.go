//go:build e2e

package e2e_test

import (
	"context"
	"errors"
	"flag"
	"os"
	"path/filepath"
	"reflect"
	"strconv"
	"strings"
	"testing"
	"time"

	"github.com/grusmi/grusmi/sdk/go/examples/hello/hello"
	"github.com/grusmi/grusmi/sdk/go/kernel"
	"github.com/grusmi/grusmi/sdk/go/stubgen"
)

var update = flag.Bool("update", false, "rewrite the checked-in stubs")

func programSource(t *testing.T, program string) string {
	t.Helper()
	source, err := os.ReadFile(filepath.Join("testdata", program+".grus"))
	if err != nil {
		t.Fatalf("read the source of %s: %v", program, err)
	}
	return string(source)
}

func ready(t *testing.T, program string) (*daemon, *fakeCore, *kernel.Client) {
	t.Helper()
	core := startFakeCore(t)
	d := startDaemon(t, core.baseURL())
	d.install(programSource(t, program))
	d.allowThisTest(program)
	return d, core, d.dial()
}

func (d *daemon) dial() *kernel.Client {
	d.t.Helper()
	client, err := kernel.Dial(d.apiSocket)
	if err != nil {
		d.t.Fatalf("dial: %v", err)
	}
	d.t.Cleanup(func() { _ = client.Close() })
	return client
}

func requireFreshStub(t *testing.T, client *kernel.Client, program, path string) {
	t.Helper()
	description, err := client.Describe(timeout(t), program)
	if err != nil {
		t.Fatalf("describe: %v", err)
	}
	inputs := make([]stubgen.Input, 0, len(description.Inputs))
	for _, input := range description.Inputs {
		inputs = append(inputs, stubgen.Input{Name: input.Name, Schema: input.Schema})
	}
	_, generated, err := stubgen.Generate(stubgen.Description{
		Program: description.Program,
		Digest:  description.Digest,
		Inputs:  inputs,
		Output:  description.Output,
	})
	if err != nil {
		t.Fatalf("generate: %v", err)
	}
	if *update {
		if err := os.WriteFile(path, generated, 0o644); err != nil {
			t.Fatalf("write the stub: %v", err)
		}
	}
	checkedIn, err := os.ReadFile(path)
	if err != nil {
		t.Fatalf("read the checked-in stub: %v", err)
	}
	if string(checkedIn) != string(generated) {
		t.Fatalf("the checked-in stub is stale; run go test -tags e2e ./e2e/ -update\n%s", generated)
	}
}

func timeout(t *testing.T) context.Context {
	t.Helper()
	ctx, cancel := context.WithTimeout(context.Background(), 60*time.Second)
	t.Cleanup(cancel)
	return ctx
}

func TestHelloRunsEndToEnd(t *testing.T) {
	_, _, client := ready(t, "hello")
	ctx := timeout(t)
	requireFreshStub(t, client, "hello", "../examples/hello/hello/hello.go")

	greeting, err := hello.Run(ctx, client, hello.Input{Who: "Ana"})

	if err != nil {
		t.Fatalf("hello.Run: %v", err)
	}
	if want := "line 12(line 11(Ana),line 10(Ana))"; greeting.Unverified() != want {
		t.Fatalf("output = %s, want %q", greeting, want)
	}
}

func TestAProgramOfActionsNeedsNoModelAndShowsItsLines(t *testing.T) {
	d, core, client := ready(t, "notice")
	ctx := timeout(t)

	description, err := client.Describe(ctx, "notice")
	if err != nil {
		t.Fatalf("describe: %v", err)
	}
	if want := []kernel.Permission{{Can: "sys_tell", Lines: []uint32{5, 6}}}; !reflect.DeepEqual(description.Permissions, want) {
		t.Fatalf("permissions = %+v, want %+v", description.Permissions, want)
	}
	if shown := d.grusmi("program", "show", "notice"); !strings.Contains(shown, "kernel  sys_tell  lines 5, 6") {
		t.Fatalf("the program does not show its lines:\n%s", shown)
	}
	served := core.requests()
	result, err := client.Run(ctx, kernel.Request{Program: "notice", Digest: description.Digest, Arguments: map[string]any{"who": "Ana"}})
	if err != nil {
		t.Fatalf("run: %v", err)
	}
	if string(result.Output) != `"Ana"` {
		t.Fatalf("output = %s", result.Output)
	}
	if core.requests() != served {
		t.Fatalf("an action reached the core: %d requests became %d", served, core.requests())
	}
	trace := d.grusmi("job", "trace", strconv.FormatUint(result.Job, 10))
	if !strings.Contains(trace, "    told: Ana\n") || !strings.Contains(trace, "    told: that is all\n") {
		t.Fatalf("the trace does not say what the operator was told:\n%s", trace)
	}
}

func TestSameRequestIDSameJob(t *testing.T) {
	_, core, client := ready(t, "hello")
	ctx := timeout(t)
	request := kernel.Request{
		Program:   hello.Program,
		Digest:    hello.Digest,
		Arguments: map[string]any{"who": "Ana"},
		RequestID: "retry-1",
	}

	first, err := client.Run(ctx, request)
	if err != nil {
		t.Fatalf("first run: %v", err)
	}
	served := core.requests()
	again, err := client.Run(ctx, request)
	if err != nil {
		t.Fatalf("second run: %v", err)
	}

	if first.Job != again.Job {
		t.Fatalf("jobs differ: %d and %d", first.Job, again.Job)
	}
	if string(first.Output) != string(again.Output) {
		t.Fatalf("outputs differ: %q and %q", first.Output, again.Output)
	}
	if core.requests() != served {
		t.Fatalf("the retry reached the core: %d requests became %d", served, core.requests())
	}
}

func TestStaleStubGetsErrChanged(t *testing.T) {
	d, core, client := ready(t, "hello")
	ctx := timeout(t)
	if _, err := hello.Run(ctx, client, hello.Input{Who: "Ana"}); err != nil {
		t.Fatalf("run before the reinstall: %v", err)
	}
	d.install(strings.Replace(programSource(t, "hello"), "short hello", "brief hello", 1))
	d.allowThisTest("hello")
	served := core.requests()

	_, err := hello.Run(ctx, client, hello.Input{Who: "Ana"})

	if !errors.Is(err, kernel.ErrChanged) {
		t.Fatalf("error = %v, want kernel.ErrChanged", err)
	}
	if core.requests() != served {
		t.Fatalf("a stale stub ran something: %d requests became %d", served, core.requests())
	}
}
