//go:build e2e

package e2e_test

import (
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"regexp"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
)

var (
	programLine  = regexp.MustCompile(`(?m)^Line (\d+)\.$`)
	variableLine = regexp.MustCompile(`(?m)^Variable \w+: (.*)$`)
)

type fakeCore struct {
	server *httptest.Server
	served atomic.Int64
	gate   atomic.Pointer[chan struct{}]
	speech atomic.Int64
}

type resultSchema struct {
	Type       string                   `json:"type"`
	Minimum    json.Number              `json:"minimum"`
	Enum       []string                 `json:"enum"`
	Items      *resultSchema            `json:"items"`
	Properties map[string]*resultSchema `json:"properties"`
}

func startFakeCore(t *testing.T) *fakeCore {
	t.Helper()
	core := &fakeCore{}
	mux := http.NewServeMux()
	mux.HandleFunc("/v1/chat/completions", core.complete)
	mux.HandleFunc("/", func(w http.ResponseWriter, _ *http.Request) {
		w.WriteHeader(http.StatusOK)
	})
	core.server = httptest.NewServer(mux)
	t.Cleanup(core.server.Close)
	return core
}

func (c *fakeCore) baseURL() string {
	return c.server.URL + "/v1"
}

func (c *fakeCore) requests() int64 {
	return c.served.Load()
}

func (c *fakeCore) hold() (release func()) {
	gate := make(chan struct{})
	c.gate.Store(&gate)
	return sync.OnceFunc(func() {
		c.gate.Store(nil)
		close(gate)
	})
}

func (c *fakeCore) complete(w http.ResponseWriter, r *http.Request) {
	var request struct {
		Messages []struct {
			Role    string  `json:"role"`
			Content *string `json:"content"`
		} `json:"messages"`
		Tools []struct {
			Function struct {
				Name       string `json:"name"`
				Parameters struct {
					Properties struct {
						Result *resultSchema `json:"result"`
					} `json:"properties"`
				} `json:"parameters"`
			} `json:"function"`
		} `json:"tools"`
	}
	if err := json.NewDecoder(r.Body).Decode(&request); err != nil {
		http.Error(w, err.Error(), http.StatusBadRequest)
		return
	}
	c.served.Add(1)
	if gate := c.gate.Load(); gate != nil {
		select {
		case <-*gate:
		case <-r.Context().Done():
			return
		}
	}
	prompt := ""
	for _, message := range request.Messages {
		if message.Role == "user" && message.Content != nil {
			prompt = *message.Content
			break
		}
	}
	schema := &resultSchema{Type: "string"}
	for _, tool := range request.Tools {
		if tool.Function.Name == "sys_exit" && tool.Function.Parameters.Properties.Result != nil {
			schema = tool.Function.Parameters.Properties.Result
		}
	}
	arguments, err := json.Marshal(map[string]any{"result": schema.smallest(c.answer(prompt))})
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	reply := map[string]any{
		"choices": []any{map[string]any{
			"index":         0,
			"finish_reason": "tool_calls",
			"message": map[string]any{
				"role":    "assistant",
				"content": nil,
				"tool_calls": []any{map[string]any{
					"id":   "call_1",
					"type": "function",
					"function": map[string]any{
						"name":      "sys_exit",
						"arguments": string(arguments),
					},
				}},
			},
		}},
		"usage": map[string]any{"prompt_tokens": 10, "completion_tokens": 5},
	}
	w.Header().Set("Content-Type", "application/json")
	_ = json.NewEncoder(w).Encode(reply)
}

func (s *resultSchema) smallest(text string) any {
	switch {
	case s.Enum != nil:
		return s.Enum[0]
	case s.Type == "integer", s.Type == "number":
		if s.Minimum == "" {
			return 0
		}
		return s.Minimum
	case s.Type == "boolean":
		return true
	case s.Type == "array":
		return []any{s.Items.smallest(text)}
	case s.Type == "object":
		fields := make(map[string]any, len(s.Properties))
		for name, field := range s.Properties {
			fields[name] = field.smallest(text)
		}
		return fields
	}
	return text
}

func (c *fakeCore) answer(prompt string) string {
	if length := c.speech.Load(); length > 0 {
		return strings.Repeat("x", int(length))
	}
	line := "0"
	if found := programLine.FindStringSubmatch(prompt); found != nil {
		line = found[1]
	}
	var values []string
	for _, variable := range variableLine.FindAllStringSubmatch(prompt, -1) {
		values = append(values, variable[1])
	}
	return fmt.Sprintf("line %s(%s)", line, strings.Join(values, ","))
}
