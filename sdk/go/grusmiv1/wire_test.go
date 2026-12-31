package grusmiv1_test

import (
	"testing"

	"google.golang.org/protobuf/proto"

	"github.com/grusmi/grusmi/sdk/go/grusmiv1"
)

func TestLaunchRequestRoundTrip(t *testing.T) {
	request := &grusmiv1.LaunchRequest{
		Program:       "triage",
		Digest:        "abc123",
		ArgumentsJson: map[string]string{"t": `"How do I reset it?"`, "level": "4"},
		RequestId:     "retry-1",
	}

	encoded, err := proto.Marshal(request)
	if err != nil {
		t.Fatalf("marshal: %v", err)
	}
	decoded := &grusmiv1.LaunchRequest{}
	if err := proto.Unmarshal(encoded, decoded); err != nil {
		t.Fatalf("unmarshal: %v", err)
	}

	if !proto.Equal(request, decoded) {
		t.Fatalf("round trip changed the message: %v != %v", request, decoded)
	}
}
