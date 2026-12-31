package kernel_test

import (
	"context"
	"net"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/grusmi/grusmi/sdk/go/kernel"
)

func place(t *testing.T) (user string, system string) {
	t.Helper()
	dir := t.TempDir()
	t.Setenv("GRUSMI_API_SOCKET", "")
	t.Setenv("XDG_RUNTIME_DIR", dir)
	user = filepath.Join(dir, "grusmi", "grusmi-api.sock")
	if err := os.Mkdir(filepath.Dir(user), 0o700); err != nil {
		t.Fatal(err)
	}
	system = filepath.Join(dir, "system.sock")
	t.Cleanup(kernel.SetSystemSocket(system))
	return user, system
}

func listen(t *testing.T, socket string) *net.UnixListener {
	t.Helper()
	listener, err := net.ListenUnix("unix", &net.UnixAddr{Name: socket, Net: "unix"})
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = listener.Close() })
	return listener
}

func leaveDead(t *testing.T, socket string) {
	t.Helper()
	listener := listen(t, socket)
	listener.SetUnlinkOnClose(false)
	if err := listener.Close(); err != nil {
		t.Fatal(err)
	}
}

func expectSocket(t *testing.T, want string) {
	t.Helper()
	if got := kernel.DefaultSocket(); got != want {
		t.Fatalf("socket = %s, want %s", got, want)
	}
}

func TestDefaultSocketSkipsADeadUserSocket(t *testing.T) {
	user, system := place(t)
	leaveDead(t, user)
	expectSocket(t, user)
	listen(t, system)
	expectSocket(t, system)
}

func TestDefaultSocketPrefersTheUserSocketThatAnswers(t *testing.T) {
	user, system := place(t)
	listen(t, system)
	expectSocket(t, system)
	listen(t, user)
	expectSocket(t, user)
}

func TestDefaultSocketObeysTheEnvironment(t *testing.T) {
	user, _ := place(t)
	listen(t, user)
	t.Setenv("GRUSMI_API_SOCKET", "/somewhere/else.sock")
	expectSocket(t, "/somewhere/else.sock")
}

func TestWithoutAnyDaemonTheErrorNamesTheUserSocket(t *testing.T) {
	user, _ := place(t)
	expectSocket(t, user)
}

func TestADeniedSocketNamesThePath(t *testing.T) {
	if os.Getuid() == 0 {
		t.Skip("root is never denied")
	}
	_, system := place(t)
	listen(t, system)
	if err := os.Chmod(system, 0); err != nil {
		t.Fatal(err)
	}
	expectSocket(t, system)
	client, err := kernel.Dial("")
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = client.Close() }()
	_, err = client.Describe(context.Background(), "notes")
	if err == nil || !strings.Contains(err.Error(), "permission denied") || !strings.Contains(err.Error(), system) {
		t.Fatalf("err = %v", err)
	}
}

func forget(t *testing.T) {
	t.Helper()
	for _, name := range []string{"GRUSMI_API_SOCKET", "XDG_RUNTIME_DIR", "XDG_DATA_HOME", "HOME"} {
		t.Setenv(name, "")
	}
}

func TestWithoutAHomeOnlyTheSystemSocketIsTried(t *testing.T) {
	_, system := place(t)
	forget(t)
	t.Chdir(t.TempDir())
	planted := filepath.Join(".local", "share", "grusmi", "grusmi-api.sock")
	if err := os.MkdirAll(filepath.Dir(planted), 0o700); err != nil {
		t.Fatal(err)
	}
	listen(t, planted)
	expectSocket(t, system)
	listen(t, system)
	expectSocket(t, system)
}

func TestARelativeVariableIsSkipped(t *testing.T) {
	_, system := place(t)
	home := t.TempDir()
	for _, name := range []string{"XDG_RUNTIME_DIR", "XDG_DATA_HOME", "HOME"} {
		forget(t)
		t.Setenv(name, "here")
		expectSocket(t, system)
	}
	t.Setenv("XDG_RUNTIME_DIR", "here")
	t.Setenv("HOME", home)
	expectSocket(t, filepath.Join(home, ".local", "share", "grusmi", "grusmi-api.sock"))
}

func TestARelativeSocketIsNeverDialed(t *testing.T) {
	place(t)
	for _, socket := range []string{"grusmi-api.sock", "./a.sock", "@abstract"} {
		client, err := kernel.Dial(socket)
		if err == nil {
			_ = client.Close()
			t.Fatalf("%s was accepted", socket)
		}
		if !strings.Contains(err.Error(), "not absolute") || !strings.Contains(err.Error(), socket) {
			t.Fatalf("err = %v", err)
		}
	}
	t.Setenv("GRUSMI_API_SOCKET", "a.sock")
	if _, err := kernel.Dial(""); err == nil {
		t.Fatal("a relative GRUSMI_API_SOCKET was accepted")
	}
}

func TestADeniedUserSocketIsNotReplacedByTheSystemOne(t *testing.T) {
	if os.Getuid() == 0 {
		t.Skip("root is never denied")
	}
	user, system := place(t)
	listen(t, system)
	listen(t, user)
	if err := os.Chmod(user, 0); err != nil {
		t.Fatal(err)
	}
	expectSocket(t, user)
}
