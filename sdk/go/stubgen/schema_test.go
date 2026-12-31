package stubgen_test

import (
	"encoding/json"
	"strings"
	"testing"

	"github.com/grusmi/grusmi/sdk/go/stubgen"
)

const (
	text      = `{"type":"string"}`
	integer   = `{"maximum":5,"minimum":1,"type":"integer"}`
	diagnosis = `{"additionalProperties":false,"properties":{
		"cause":{"type":"string"},
		"certainty":{"maximum":1,"minimum":0.5,"type":"number"},
		"files":{"items":{"type":"string"},"type":"array"},
		"kind":{"enum":["bug","question"],"type":"string"},
		"module":{"type":"string"},
		"severity":{"maximum":5,"minimum":1,"type":"integer"},
		"urgent":{"type":"boolean"}
	},"required":["cause","module","severity","certainty","urgent","kind","files"],"title":"diagnosis","type":"object"}`
	origin = `{"additionalProperties":false,"properties":{
		"pages":{"items":{"type":"string"},"type":"array"},
		"site":{"type":"string"}
	},"required":["site","pages"],"title":"origin","type":"object"}`
)

func input(name, schema string) stubgen.Input {
	return stubgen.Input{Name: name, Schema: json.RawMessage(schema)}
}

func texts(names ...string) []stubgen.Input {
	var inputs []stubgen.Input
	for _, name := range names {
		inputs = append(inputs, input(name, text))
	}
	return inputs
}

func returning(schema string) stubgen.Description {
	return stubgen.Description{Program: "p", Digest: digest, Output: json.RawMessage(schema)}
}

func record(fields ...string) string {
	var properties, required []string
	for i := 0; i < len(fields); i += 2 {
		properties = append(properties, `"`+fields[i]+`":`+fields[i+1])
		required = append(required, `"`+fields[i]+`"`)
	}
	return `{"additionalProperties":false,"properties":{` + strings.Join(properties, ",") +
		`},"required":[` + strings.Join(required, ",") + `],"title":"r","type":"object"}`
}

func generated(t *testing.T, description stubgen.Description) string {
	t.Helper()
	_, src, err := stubgen.Generate(description)
	if err != nil {
		t.Fatalf("generate: %v", err)
	}
	return string(src)
}

func TestFieldsKeepTheirDeclaredOrder(t *testing.T) {
	src := generated(t, returning(record("zeta", text, "alpha", text, "mid", text)))

	zeta, alpha, mid := strings.Index(src, "\tZeta "), strings.Index(src, "\tAlpha "), strings.Index(src, "\tMid ")
	if zeta < 0 || alpha < zeta || mid < alpha {
		t.Fatalf("the fields lost their order:\n%s", src)
	}
}

func TestAnOutputThatIsNotARecord(t *testing.T) {
	for schema, want := range map[string]string{
		text:                                    "type Output = kernel.Untrusted\n",
		integer:                                 "type Output = int64\n",
		`{"type":"number"}`:                     "type Output = float64\n",
		`{"type":"boolean"}`:                    "type Output = bool\n",
		`{"items":` + text + `,"type":"array"}`: "type Output = []kernel.Untrusted\n",
		`{"enum":["a","b"],"type":"string"}`:    "type Output string\n",
		`{"items":{"enum":["a","b"],"type":"string"},"type":"array"}`: "type Output = []OutputItem\n",
	} {
		if src := generated(t, returning(schema)); !strings.Contains(src, want) {
			t.Errorf("schema %s lacks %q:\n%s", schema, want, src)
		}
	}
}

func TestClashingIdentifiersAreRejected(t *testing.T) {
	options := `{"enum":["bug","other"],"type":"string"}`
	twins := `{"enum":["a_b","a__b"],"type":"string"}`
	for name, tc := range map[string]struct {
		description stubgen.Description
		names       []string
	}{
		"an option and a field": {returning(record("kind", options, "kind_bug", options)), []string{`"bug"`, `"kind_bug"`, "OutputKindBug"}},
		"two options":           {returning(record("kind", twins)), []string{`"a_b"`, `"a__b"`, "OutputKindAB"}},
		"two fields":            {returning(record("ticket_id", text, "ticket__id", text)), []string{`"ticket_id"`, `"ticket__id"`, "TicketID"}},
	} {
		t.Run(name, func(t *testing.T) {
			_, _, err := stubgen.Generate(tc.description)

			if err == nil {
				t.Fatal("the clash was accepted")
			}
			for _, name := range tc.names {
				if !strings.Contains(err.Error(), name) {
					t.Fatalf("error %q does not name %s", err, name)
				}
			}
		})
	}
}

func TestAnUnsupportedSchemaAsksToUpdateTheSDK(t *testing.T) {
	for _, schema := range []string{
		``,
		`null`,
		`[]`,
		`{}`,
		`{"type":"null"}`,
		`{"type":["string","null"]}`,
		`{"$ref":"#"}`,
		`{"type":"string","format":"date"}`,
		`{"type":"string","enum":[]}`,
		`{"type":"array"}`,
		`{"items":{"items":{"type":"string"},"type":"array"},"type":"array"}`,
		`{"items":` + origin + `,"type":"array"}`,
		`{"type":"object","additionalProperties":true}`,
		`{"additionalProperties":false,"properties":{"a":{"type":"string"},"b":{"type":"string"}},"required":["a"],"title":"r","type":"object"}`,
		`{"additionalProperties":false,"properties":{"a":{"type":"string"}},"required":["a","b"],"title":"r","type":"object"}`,
		`{"type":"string"} {}`,
	} {
		_, _, output := stubgen.Generate(returning(schema))
		described := returning(text)
		described.Inputs = []stubgen.Input{input("t", schema)}
		_, _, asInput := stubgen.Generate(described)

		for _, err := range []error{output, asInput} {
			if err == nil || !strings.Contains(err.Error(), "update the sdk") {
				t.Errorf("schema %q gave %v", schema, err)
			}
		}
	}
}

func TestAFieldNameThatGoCannotWriteIsAClearError(t *testing.T) {
	for _, name := range []string{"_1", "_2fa", "2fa", "_"} {
		_, _, err := stubgen.Generate(returning(record(name, text)))

		want := `the output field "` + name + `" cannot be a go field`
		if err == nil || !strings.Contains(err.Error(), want) {
			t.Errorf("error = %v, want %s", err, want)
		}
	}
}
