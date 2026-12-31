package stubgen

import (
	"bytes"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"strings"
)

var errUnsupported = errors.New("the schema is not supported by this version; update the sdk")

type schema struct {
	Type                 string             `json:"type"`
	Minimum              json.RawMessage    `json:"minimum"`
	Maximum              json.RawMessage    `json:"maximum"`
	Enum                 []string           `json:"enum"`
	Items                *schema            `json:"items"`
	Title                string             `json:"title"`
	Properties           map[string]*schema `json:"properties"`
	Required             []string           `json:"required"`
	AdditionalProperties *bool              `json:"additionalProperties"`
}

func readSchema(raw json.RawMessage) (*schema, error) {
	decoder := json.NewDecoder(bytes.NewReader(raw))
	decoder.DisallowUnknownFields()
	var read *schema
	if err := decoder.Decode(&read); err != nil {
		return nil, fmt.Errorf("%w: %w", errUnsupported, err)
	}
	if _, err := decoder.Token(); !errors.Is(err, io.EOF) || !read.supported() {
		return nil, errUnsupported
	}
	return read, nil
}

func (s *schema) supported() bool {
	if s == nil {
		return false
	}
	switch s.Type {
	case "string":
		return s.Enum == nil || len(s.Enum) > 0
	case "integer", "number", "boolean":
		return true
	case "array":
		return s.Items.supported() && s.Items.Type != "array" && s.Items.Type != "object"
	case "object":
		return s.supportedRecord()
	}
	return false
}

func (s *schema) supportedRecord() bool {
	if s.AdditionalProperties == nil || *s.AdditionalProperties || len(s.Required) != len(s.Properties) {
		return false
	}
	for _, name := range s.Required {
		if !s.Properties[name].supported() {
			return false
		}
	}
	return len(s.Required) > 0
}

type field struct {
	Name     string
	Argument string
	Type     string
}

type declarations struct {
	text    string
	taken   map[string]string
	records map[string][]field
	written []string
	options bool
}

func (d *declarations) claim(name, origin string) error {
	if other, clash := d.taken[name]; clash {
		return fmt.Errorf("%s and %s both become %s", other, origin, name)
	}
	d.taken[name] = origin
	return nil
}

func (d *declarations) typeOf(s *schema, name, origin string) (string, error) {
	switch {
	case s.Type == "integer":
		return "int64", nil
	case s.Type == "number":
		return "float64", nil
	case s.Type == "boolean":
		return "bool", nil
	case s.Type == "array":
		items, err := d.typeOf(s.Items, name, origin)
		return "[]" + items, err
	case s.Type == "object":
		return name, d.record(s, name, origin)
	case s.Enum != nil:
		return name, d.choice(s.Enum, name, origin)
	}
	return d.text, nil
}

func (d *declarations) record(s *schema, name, origin string) error {
	if err := d.claim(name, origin); err != nil {
		return err
	}
	position := len(d.written)
	d.written = append(d.written, "")
	fields, err := d.fields(s.Required, func(argument string) *schema { return s.Properties[argument] }, name, origin+" field")
	if err != nil {
		return err
	}
	d.records[name] = fields
	var source strings.Builder
	fmt.Fprintf(&source, "type %s struct {\n", name)
	for _, field := range fields {
		fmt.Fprintf(&source, "%s %s `json:%q`\n", field.Name, field.Type, field.Argument)
	}
	source.WriteString("}\n")
	d.written[position] = source.String()
	return nil
}

func (d *declarations) fields(names []string, schemaOf func(string) *schema, prefix, origin string) ([]field, error) {
	fields := make([]field, 0, len(names))
	taken := make(map[string]string, len(names))
	for _, argument := range names {
		name := fieldName(argument)
		if !validInput.MatchString(argument) {
			return nil, fmt.Errorf("%s %q cannot be a go field", origin, argument)
		}
		if other, clash := taken[name]; clash {
			return nil, fmt.Errorf("%s %q and %q both become the field %s", origin, other, argument, name)
		}
		taken[name] = argument
		kind, err := d.typeOf(schemaOf(argument), prefix+name, fmt.Sprintf("%s %q", origin, argument))
		if err != nil {
			return nil, err
		}
		fields = append(fields, field{Name: name, Argument: argument, Type: kind})
	}
	return fields, nil
}

func (d *declarations) choice(options []string, name, origin string) error {
	if err := d.claim(name, origin); err != nil {
		return err
	}
	d.options = true
	constants := make([]string, 0, len(options))
	var source strings.Builder
	fmt.Fprintf(&source, "type %s string\n\nconst (\n", name)
	for _, option := range options {
		if !validInput.MatchString(option) {
			return fmt.Errorf("the option %q of %s cannot be a go constant", option, origin)
		}
		constant := name + fieldName(option)
		if err := d.claim(constant, fmt.Sprintf("the option %q of %s", option, origin)); err != nil {
			return err
		}
		constants = append(constants, constant)
		fmt.Fprintf(&source, "%s %s = %q\n", constant, name, option)
	}
	fmt.Fprintf(&source, `)

func (v *%[1]s) UnmarshalJSON(data []byte) error {
	var text string
	if err := json.Unmarshal(data, &text); err != nil {
		return err
	}
	switch option := %[1]s(text); option {
	case %[2]s:
		*v = option
		return nil
	}
	return errors.New("the value of %[1]s is not one of its options")
}
`, name, strings.Join(constants, ", "))
	d.written = append(d.written, source.String())
	return nil
}

func (d *declarations) output(s *schema) error {
	const name, origin = "Output", "the output"
	switch {
	case s.Type == "object":
		return d.record(s, name, origin)
	case s.Type == "string" && s.Enum != nil:
		return d.choice(s.Enum, name, origin)
	}
	position := len(d.written)
	d.written = append(d.written, "")
	kind, err := d.typeOf(s, name+"Item", origin)
	d.written[position] = fmt.Sprintf("type %s = %s\n", name, kind)
	return err
}

func (d *declarations) lists(fields []field, path string) []field {
	var found []field
	for _, field := range fields {
		field.Name = path + "." + field.Name
		if strings.HasPrefix(field.Type, "[]") {
			found = append(found, field)
		}
		found = append(found, d.lists(d.records[field.Type], field.Name)...)
	}
	return found
}
