package kernel_test

import (
	"encoding/json"
	"fmt"
	"strings"
	"testing"

	"github.com/grusmi/grusmi/sdk/go/kernel"
)

const hostile = "\x1b[31m\n\"rm\" \u202e"

func untrusted(t *testing.T, text string) kernel.Untrusted {
	t.Helper()
	encoded, err := json.Marshal(text)
	if err != nil {
		t.Fatalf("marshal: %v", err)
	}
	var value kernel.Untrusted
	if err := json.Unmarshal(encoded, &value); err != nil {
		t.Fatalf("unmarshal: %v", err)
	}
	return value
}

func TestUntrustedIsEscapedWhenPrinted(t *testing.T) {
	value := untrusted(t, hostile)
	failed := &kernel.ProgramError{Job: 1, State: kernel.StateFailed, Failure: value}
	type visible struct{ Cause kernel.Untrusted }
	type hidden struct{ cause kernel.Untrusted }

	for name, printed := range map[string]string{
		"Sprint":       fmt.Sprint(value),
		"%s":           fmt.Sprintf("%s", value),
		"%v":           fmt.Sprintf("%v", value),
		"%+v":          fmt.Sprintf("%+v", value),
		"%#v":          fmt.Sprintf("%#v", value),
		"%q":           fmt.Sprintf("%q", value),
		"exported":     fmt.Sprintf("%v", visible{value}),
		"unexported":   fmt.Sprintf("%v", hidden{value}),
		"pointer":      fmt.Sprintf("%+v", &visible{value}),
		"slice":        fmt.Sprint([]kernel.Untrusted{value}),
		"ProgramError": failed.Error(),
		"error value":  fmt.Sprintf("%+v", *failed),
	} {
		if strings.ContainsAny(printed, "\x1b\n\u202e") {
			t.Errorf("%s printed the raw text: %q", name, printed)
		}
		if !strings.Contains(printed, "31m") {
			t.Errorf("%s lost the text: %q", name, printed)
		}
	}
	if value.Unverified() != hostile {
		t.Fatalf("unverified = %q, want %q", value.Unverified(), hostile)
	}
}

func TestUntrustedRoundTripsAsAJSONString(t *testing.T) {
	for _, text := range []string{"", "Ana", hostile, `a "quoted" \ text`} {
		value := untrusted(t, text)

		encoded, err := json.Marshal(value)
		if err != nil {
			t.Fatalf("marshal: %v", err)
		}
		var plain string
		if err := json.Unmarshal(encoded, &plain); err != nil || plain != text {
			t.Fatalf("round trip = %q, %v, want %q", plain, err, text)
		}
		if value != untrusted(t, text) {
			t.Fatalf("two values with the text %q are not equal", text)
		}
	}
	if untrusted(t, "") != (kernel.Untrusted{}) {
		t.Fatal("an empty text is not the zero value")
	}
	for _, other := range []string{"4", "{}", "null", " null "} {
		var value kernel.Untrusted
		if err := json.Unmarshal([]byte(other), &value); err == nil {
			t.Fatalf("%q was read as text", other)
		}
	}
	var output struct{ Cause kernel.Untrusted }
	if err := json.Unmarshal([]byte(`{"Cause":null}`), &output); err == nil {
		t.Fatal("a null field was read as an empty text")
	}
}
