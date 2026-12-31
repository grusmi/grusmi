package kernel

import "slices"

type Option func(*Request)

func WithRequestID(id string) Option {
	return func(r *Request) { r.RequestID = id }
}

func WithPublic(names ...string) Option {
	return func(r *Request) { r.Public = append(slices.Clone(r.Public), names...) }
}

func WithConfidential(names ...string) Option {
	return func(r *Request) { r.Confidential = append(slices.Clone(r.Confidential), names...) }
}

func (r Request) With(options ...Option) Request {
	for _, option := range options {
		option(&r)
	}
	return r
}
