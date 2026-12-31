//go:build e2e

package e2e_test

import (
	"bytes"
	"encoding/json"
	"errors"
	"fmt"
	"net"
	"os"
	"os/exec"
	"path/filepath"
	"sync"
	"syscall"
	"testing"
	"time"
)

var (
	grusmidBinary string
	grusmiBinary  string
	openaiPackage string
)

func TestMain(m *testing.M) {
	os.Exit(run(m))
}

func run(m *testing.M) int {
	root, err := filepath.Abs(filepath.Join("..", "..", ".."))
	if err != nil {
		fmt.Fprintln(os.Stderr, "resolve the repository root:", err)
		return 1
	}
	target := os.Getenv("CARGO_TARGET_DIR")
	if target == "" {
		target = filepath.Join(root, "target")
	}
	if err := os.MkdirAll(target, 0o755); err != nil {
		fmt.Fprintln(os.Stderr, "create the target folder:", err)
		return 1
	}
	installed, err := os.MkdirTemp(target, "e2e-")
	if err != nil {
		fmt.Fprintln(os.Stderr, "create the folder of the binaries:", err)
		return 1
	}
	defer func() { _ = os.RemoveAll(installed) }()
	if err := build(root, target, installed); err != nil {
		fmt.Fprintln(os.Stderr, "build the binaries:", err)
		return 1
	}
	grusmidBinary = filepath.Join(installed, "grusmid")
	grusmiBinary = filepath.Join(installed, "grusmi")
	openaiPackage = filepath.Join(installed, "openai")
	return m.Run()
}

func build(root, target, installed string) error {
	for _, command := range [][]string{
		{"cargo", "build", "--locked", "-p", "grusmid", "-p", "grusmi-cli"},
		{filepath.Join(root, "contrib", "package-drivers.sh"), installed},
	} {
		run := exec.Command(command[0], command[1:]...)
		run.Dir = root
		run.Stdout = os.Stderr
		run.Stderr = os.Stderr
		if err := run.Run(); err != nil {
			return fmt.Errorf("%s: %w", command[0], err)
		}
	}
	for _, name := range []string{"grusmid", "grusmi"} {
		if err := os.Link(filepath.Join(target, "debug", name), filepath.Join(installed, name)); err != nil {
			return err
		}
	}
	return nil
}

type daemon struct {
	t         *testing.T
	dir       string
	socket    string
	apiSocket string
	logs      *lockedBuffer
	stop      func()
}

type lockedBuffer struct {
	mu     sync.Mutex
	buffer bytes.Buffer
}

func (b *lockedBuffer) Write(p []byte) (int, error) {
	b.mu.Lock()
	defer b.mu.Unlock()
	return b.buffer.Write(p)
}

func (b *lockedBuffer) String() string {
	b.mu.Lock()
	defer b.mu.Unlock()
	return b.buffer.String()
}

func startDaemon(t *testing.T, coreURL string) *daemon {
	t.Helper()
	dir := t.TempDir()
	d := &daemon{
		t:         t,
		dir:       dir,
		socket:    filepath.Join(dir, "op.sock"),
		apiSocket: filepath.Join(dir, "api.sock"),
		logs:      &lockedBuffer{},
	}
	config := fmt.Sprintf("[[nodes]]\nname = \"fake\"\ndriver = \"openai\"\nclass = \"core\"\nmax_confidentiality = \"confidential\"\n[nodes.settings]\nbase_url = %q\nmodel = \"fake\"\n[nodes.core]\nconcurrency = 4\n", coreURL)
	configPath := filepath.Join(dir, "daemon.toml")
	if err := os.WriteFile(configPath, []byte(config), 0o600); err != nil {
		t.Fatalf("write the daemon config: %v", err)
	}

	d.start()
	t.Cleanup(func() {
		d.stop()
		if t.Failed() {
			t.Logf("grusmid logs:\n%s", d.logs.String())
		}
	})
	d.approved("driver", "install", openaiPackage)
	return d
}

func (d *daemon) driver() driverProcess {
	d.t.Helper()
	var shown struct {
		Node struct {
			Process driverProcess `json:"process"`
		} `json:"node"`
	}
	output := d.grusmi("node", "show", "fake", "--json")
	if err := json.Unmarshal([]byte(output), &shown); err != nil {
		d.t.Fatalf("read the node: %v\n%s", err, output)
	}
	return shown.Node.Process
}

type driverProcess struct {
	State      string `json:"state"`
	Generation int    `json:"generation"`
	PID        int    `json:"pid"`
}

func (d *daemon) restart() {
	d.t.Helper()
	d.stop()
	d.start()
}

func (d *daemon) start() {
	d.t.Helper()
	cmd := exec.Command(grusmidBinary,
		"--config", filepath.Join(d.dir, "daemon.toml"),
		"--state-dir", filepath.Join(d.dir, "state"),
		"--socket", d.socket,
		"--api-socket", d.apiSocket,
	)
	cmd.Env = []string{"PATH=" + os.Getenv("PATH"), "HOME=" + d.dir, "XDG_RUNTIME_DIR=" + d.dir}
	cmd.Stdout = d.logs
	cmd.Stderr = d.logs
	if err := cmd.Start(); err != nil {
		d.t.Fatalf("start grusmid: %v", err)
	}
	exited := make(chan struct{})
	go func() {
		_ = cmd.Wait()
		close(exited)
	}()
	d.stop = sync.OnceFunc(func() {
		_ = cmd.Process.Signal(syscall.SIGTERM)
		select {
		case <-exited:
		case <-time.After(10 * time.Second):
			_ = cmd.Process.Kill()
			<-exited
		}
	})

	deadline := time.After(30 * time.Second)
	for {
		select {
		case <-exited:
			d.t.Fatalf("grusmid exited early:\n%s", d.logs.String())
		case <-deadline:
			d.t.Fatalf("grusmid did not open its sockets:\n%s", d.logs.String())
		case <-time.After(50 * time.Millisecond):
		}
		if reachable(d.socket) && reachable(d.apiSocket) {
			return
		}
	}
}

func reachable(socket string) bool {
	conn, err := net.Dial("unix", socket)
	if err != nil {
		return false
	}
	_ = conn.Close()
	return true
}

func (d *daemon) grusmi(args ...string) string {
	d.t.Helper()
	cmd := exec.Command(grusmiBinary, append([]string{"--socket", d.socket}, args...)...)
	cmd.Env = []string{"PATH=" + os.Getenv("PATH"), "HOME=" + d.dir}
	output, err := cmd.CombinedOutput()
	if err != nil {
		d.t.Fatalf("grusmi %v: %v\n%s", args, err, output)
	}
	return string(output)
}

func (d *daemon) grusmiExit(args ...string) (string, int) {
	d.t.Helper()
	cmd := exec.Command(grusmiBinary, append([]string{"--socket", d.socket}, args...)...)
	cmd.Env = []string{"PATH=" + os.Getenv("PATH"), "HOME=" + d.dir}
	output, err := cmd.Output()
	var exit *exec.ExitError
	switch {
	case err == nil:
		return string(output), 0
	case errors.As(err, &exit):
		return string(output), exit.ExitCode()
	default:
		d.t.Fatalf("grusmi %v: %v", args, err)
		return "", -1
	}
}

func (d *daemon) install(source string) {
	d.t.Helper()
	file := filepath.Join(d.t.TempDir(), "program.grus")
	if err := os.WriteFile(file, []byte(source), 0o600); err != nil {
		d.t.Fatalf("write the program: %v", err)
	}
	d.approved("program", "install", file)
}

func (d *daemon) approved(command ...string) {
	d.t.Helper()
	output, code := d.grusmiExit(append(command, "--json")...)
	if code != 3 {
		d.t.Fatalf("grusmi %v exited with %d, want 3:\n%s", command, code, output)
	}
	var pending struct {
		Schema int `json:"schema"`
		Error  struct {
			Code   string `json:"code"`
			Digest string `json:"digest"`
		} `json:"error"`
	}
	if err := json.Unmarshal([]byte(output), &pending); err != nil {
		d.t.Fatalf("read the pending install: %v\n%s", err, output)
	}
	if pending.Schema != 1 || pending.Error.Code != "E_PENDING_APPROVAL" || pending.Error.Digest == "" {
		d.t.Fatalf("unexpected pending install: %s", output)
	}
	d.grusmi(append(command, "--digest", pending.Error.Digest)...)
}

func (d *daemon) allowThisTest(program string, options ...string) {
	d.t.Helper()
	exe, err := os.Executable()
	if err != nil {
		d.t.Fatalf("resolve the test executable: %v", err)
	}
	d.grusmi(append([]string{"program", "allow", program, "--exe", exe}, options...)...)
}
