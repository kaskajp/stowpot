package main

import (
	"context"
	"errors"
	"fmt"
	"net/http"
	"os"

	"github.com/kaskajp/stowpot/sdks/go"
)

func main() {
	if err := run(os.Args[1], os.Args[2]); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}

func run(origin, itemID string) error {
	client, err := stowpot.NewClient(origin, "fixture")
	if err != nil {
		return err
	}
	ctx := context.Background()
	archived := false
	_, err = client.ListItems(ctx, stowpot.ItemListOptions{
		PageOptions: stowpot.PageOptions{Limit: 5},
		Query:       "desk lamp",
		Archived:    &archived,
	})
	if err != nil {
		return err
	}
	item := stowpot.ItemInput{Title: "Desk lamp", Content: stowpot.Markdown("In the study")}
	created, err := client.CreateItem(ctx, item, "lamp-1")
	if err != nil {
		return err
	}
	if created.ID != itemID {
		return fmt.Errorf("created item ID %q, want %q", created.ID, itemID)
	}
	_, err = client.ReviseItem(ctx, itemID, 1, item)
	var failure *stowpot.APIError
	if !errors.As(err, &failure) || failure.Status != http.StatusConflict || failure.Code != "conflict" {
		return fmt.Errorf("expected a stale-revision conflict, got %v", err)
	}
	return nil
}
