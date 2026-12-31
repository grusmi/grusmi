package main

import (
	"context"
	"errors"
	"fmt"
	"io"
	"os"

	"github.com/grusmi/grusmi/sdk/go/examples/hello/hello"
	"github.com/grusmi/grusmi/sdk/go/kernel"
)

func main() {
	if err := run(context.Background(), os.Args[1:], os.Stdout); err != nil {
		fmt.Fprintln(os.Stderr, "hello:", err)
		os.Exit(1)
	}
}

func run(ctx context.Context, args []string, out io.Writer) error {
	client, err := kernel.Dial("")
	if err != nil {
		return err
	}
	defer client.Close()
	return greet(ctx, client, args, out)
}

func greet(ctx context.Context, client *kernel.Client, args []string, out io.Writer) error {
	if len(args) != 1 {
		return errors.New("usage: hello <who>")
	}
	greeting, err := hello.Run(ctx, client, hello.Input{Who: args[0]})
	if err != nil {
		return err
	}
	_, err = fmt.Fprintln(out, greeting)
	return err
}
