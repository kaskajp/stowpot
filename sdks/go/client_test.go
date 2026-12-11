package stowpot_test

import (
	"context"
	"errors"
	"net/http"
	"net/http/httptest"
	"sync/atomic"
	"testing"

	"github.com/kaskajp/stowpot/sdks/go"
)

func TestNewClient_RejectsOriginsThatCannotSafelySendCredentials(t *testing.T) {
	tests := []struct {
		name   string
		origin string
	}{
		{"remote HTTP", "http://example.test"},
		{"embedded credentials", "https://user@example.test"},
		{"path", "https://example.test/path"},
		{"query", "https://example.test/?q=1"},
	}
	for _, tt := range tests {
		t.Run(tt.name, func(t *testing.T) {
			_, err := stowpot.NewClient(tt.origin, "test-credential")
			if err == nil {
				t.Fatal("NewClient accepted an invalid origin")
			}
		})
	}
}

func TestListItems_LeavesRedirectUnfollowed(t *testing.T) {
	var redirected atomic.Bool
	handler := http.NewServeMux()
	handler.HandleFunc("/v1/items", func(response http.ResponseWriter, req *http.Request) {
		http.Redirect(response, req, "/redirected", http.StatusTemporaryRedirect)
	})
	handler.HandleFunc("/redirected", func(response http.ResponseWriter, _ *http.Request) {
		redirected.Store(true)
		response.WriteHeader(http.StatusNoContent)
	})
	server := httptest.NewServer(handler)
	defer server.Close()
	client, err := stowpot.NewClient(server.URL, "test-credential")
	if err != nil {
		t.Fatal(err)
	}

	_, err = client.ListItems(context.Background(), stowpot.ItemListOptions{})

	var apiError *stowpot.APIError
	if !errors.As(err, &apiError) || apiError.Status != http.StatusTemporaryRedirect {
		t.Fatalf("ListItems error = %v, want HTTP 307 API error", err)
	}
	if redirected.Load() {
		t.Fatal("the SDK followed a redirect")
	}
}

func TestListItems_PropagatesContextCancellation(t *testing.T) {
	server := httptest.NewServer(http.NotFoundHandler())
	defer server.Close()
	client, err := stowpot.NewClient(server.URL, "test-credential")
	if err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithCancel(context.Background())
	cancel()

	_, err = client.ListItems(ctx, stowpot.ItemListOptions{})

	if !errors.Is(err, context.Canceled) {
		t.Fatalf("ListItems error = %v, want context.Canceled", err)
	}
}
