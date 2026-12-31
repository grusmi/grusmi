package kernel

import (
	"encoding/json"
	"errors"
	"strconv"
)

type Untrusted struct {
	quoted string
}

func newUntrusted(text string) Untrusted {
	if text == "" {
		return Untrusted{}
	}
	return Untrusted{quoted: strconv.Quote(text)}
}

func (u Untrusted) Unverified() string {
	if u.quoted == "" {
		return ""
	}
	text, err := strconv.Unquote(u.quoted)
	if err != nil {
		panic(err)
	}
	return text
}

func (u Untrusted) String() string {
	return strconv.Quote(u.Unverified())
}

func (u Untrusted) MarshalJSON() ([]byte, error) {
	return json.Marshal(u.Unverified())
}

func (u *Untrusted) UnmarshalJSON(data []byte) error {
	var text *string
	if err := json.Unmarshal(data, &text); err != nil {
		return err
	}
	if text == nil {
		return errors.New("null is not a text")
	}
	*u = newUntrusted(*text)
	return nil
}
