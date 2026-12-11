package main

import (
	"context"
	"crypto/sha256"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strings"
	"unicode/utf8"

	"github.com/kaskajp/stowpot/sdks/go"
)

const maxContentBytes = 32 << 10

func main() {
	if err := run(os.Args[1:]); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}

func run(args []string) error {
	if len(args) != 1 {
		return errors.New("usage: import-markdown FILE.md")
	}
	client, err := stowpot.NewClient(os.Getenv("STOWPOT_URL"), os.Getenv("STOWPOT_TOKEN"))
	if err != nil {
		return err
	}
	item, err := readNote(args[0])
	if err != nil {
		return err
	}
	wire, err := json.Marshal(item)
	if err != nil {
		return err
	}
	key := fmt.Sprintf("markdown-%x", sha256.Sum256(wire))
	created, err := client.CreateItem(context.Background(), item, key)
	if err != nil {
		return err
	}
	fmt.Println(created.ID)
	return nil
}

func readNote(path string) (stowpot.ItemInput, error) {
	file, err := os.Open(path)
	if err != nil {
		return stowpot.ItemInput{}, err
	}
	defer file.Close()

	data, err := io.ReadAll(io.LimitReader(file, maxContentBytes+1))
	if err != nil {
		return stowpot.ItemInput{}, err
	}
	if len(data) > maxContentBytes || !utf8.Valid(data) {
		return stowpot.ItemInput{}, errors.New("the note must be UTF-8 and fit within 32 KiB")
	}
	content := stowpot.Markdown(string(data))
	encoded, err := json.Marshal(content)
	if err != nil {
		return stowpot.ItemInput{}, err
	}
	if len(encoded) > maxContentBytes {
		return stowpot.ItemInput{}, errors.New("the encoded note exceeds 32 KiB")
	}
	filename := filepath.Base(path)
	title := strings.TrimSuffix(filename, filepath.Ext(filename))
	return stowpot.ItemInput{Title: title, Content: content}, nil
}
