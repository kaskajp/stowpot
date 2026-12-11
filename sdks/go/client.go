// Package stowpot provides a server-side client for the Stowpot REST API.
package stowpot

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/url"
	"regexp"
	"strings"
	"time"
)

const (
	requestTimeout = 10 * time.Second
	maxErrorBytes  = 64 << 10
)

var resourceIDPattern = regexp.MustCompile(`^[0-9a-fA-F]{8}(-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}$`)

// Client sends requests with a scoped credential and can be reused concurrently.
type Client struct {
	origin url.URL
	token  string
	http   *http.Client
}

// NewClient accepts an HTTPS origin or an HTTP loopback origin for local development.
func NewClient(baseURL, token string) (*Client, error) {
	origin, err := url.Parse(baseURL)
	if err != nil {
		return nil, errors.New("invalid stowpot origin")
	}
	if origin.Hostname() == "" || origin.User != nil || origin.Opaque != "" ||
		(origin.Path != "" && origin.Path != "/") || origin.RawQuery != "" ||
		origin.ForceQuery || strings.Contains(baseURL, "#") {
		return nil, errors.New("stowpot base URL must be an origin")
	}
	if origin.Scheme != "https" && !(origin.Scheme == "http" && isLoopback(origin.Hostname())) {
		return nil, errors.New("stowpot requires HTTPS except on loopback")
	}
	token = strings.TrimSpace(token)
	if token == "" || strings.ContainsAny(token, " \t\r\n") {
		return nil, errors.New("invalid stowpot token")
	}
	return &Client{
		origin: *origin,
		token:  token,
		http: &http.Client{
			Timeout: requestTimeout,
			CheckRedirect: func(_ *http.Request, _ []*http.Request) error {
				return http.ErrUseLastResponse
			},
		},
	}, nil
}

func isLoopback(host string) bool {
	return strings.EqualFold(host, "localhost") || net.ParseIP(host).IsLoopback()
}

// APIError contains the status and optional details returned by Stowpot.
type APIError struct {
	Status  int
	Code    string `json:"code"`
	Field   string `json:"field"`
	Message string `json:"message"`
}

func (failure *APIError) Error() string {
	if failure.Message != "" {
		return fmt.Sprintf("stowpot returned HTTP %d: %s", failure.Status, failure.Message)
	}
	return fmt.Sprintf("stowpot returned HTTP %d", failure.Status)
}

type request struct {
	method         string
	path           string
	query          url.Values
	body           any
	idempotencyKey string
}

func send[Result any](ctx context.Context, client *Client, call request) (Result, error) {
	var result Result
	endpoint := client.origin
	endpoint.Path = call.path
	endpoint.RawPath = ""
	endpoint.RawQuery = call.query.Encode()

	var body io.Reader
	if call.body != nil {
		encoded, err := json.Marshal(call.body)
		if err != nil {
			return result, fmt.Errorf("encode stowpot request: %w", err)
		}
		body = bytes.NewReader(encoded)
	}

	req, err := http.NewRequestWithContext(ctx, call.method, endpoint.String(), body)
	if err != nil {
		return result, fmt.Errorf("build stowpot request: %w", err)
	}
	req.Header.Set("Accept", "application/json")
	req.Header.Set("Authorization", "Bearer "+client.token)
	if body != nil {
		req.Header.Set("Content-Type", "application/json")
	}
	if call.idempotencyKey != "" {
		req.Header.Set("Idempotency-Key", call.idempotencyKey)
	}

	response, err := client.http.Do(req)
	if err != nil {
		return result, fmt.Errorf("send stowpot request: %w", err)
	}
	defer response.Body.Close()
	if response.StatusCode < http.StatusOK || response.StatusCode >= http.StatusMultipleChoices {
		return result, readAPIError(response)
	}
	err = json.NewDecoder(response.Body).Decode(&result)
	if err != nil {
		return result, fmt.Errorf("decode stowpot response: %w", err)
	}
	return result, nil
}

func readAPIError(response *http.Response) *APIError {
	var envelope struct {
		Error APIError `json:"error"`
	}
	if json.NewDecoder(io.LimitReader(response.Body, maxErrorBytes)).Decode(&envelope) != nil {
		return &APIError{Status: response.StatusCode}
	}
	envelope.Error.Status = response.StatusCode
	return &envelope.Error
}

func resource(collection, id string) (string, error) {
	if !resourceIDPattern.MatchString(id) {
		return "", errors.New("stowpot resource ID must be a UUID")
	}
	return collection + "/" + id, nil
}
