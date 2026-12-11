package stowpot

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/url"
	"strconv"
	"time"
)

const (
	itemsPath        = "/v1/items"
	contentTypesPath = "/v1/content-types"
)

// Content contains Markdown or any JSON value. RawMessage preserves JSON numbers exactly.
type Content struct {
	Format string          `json:"format"`
	Value  json.RawMessage `json:"value"`
}

// Markdown creates Markdown item content.
func Markdown(value string) Content {
	encoded, _ := json.Marshal(value)
	return Content{Format: "markdown", Value: encoded}
}

// JSONContent encodes a value for a JSON item.
func JSONContent(value any) (Content, error) {
	encoded, err := json.Marshal(value)
	if err != nil {
		return Content{}, fmt.Errorf("encode stowpot content: %w", err)
	}
	return Content{Format: "json", Value: encoded}, nil
}

// TypeVersion identifies a content type and its assigned schema version.
type TypeVersion struct {
	ID      string `json:"id"`
	Version int    `json:"version"`
}

// ItemInput is the complete content of an item revision.
type ItemInput struct {
	Title       string       `json:"title"`
	Content     Content      `json:"content"`
	Tags        []string     `json:"tags"`
	ContentType *TypeVersion `json:"content_type,omitempty"`
}

func (item ItemInput) withTags() ItemInput {
	if item.Tags == nil {
		item.Tags = []string{}
	}
	return item
}

// ItemSummary is the metadata returned in an item listing.
type ItemSummary struct {
	ID          string       `json:"id"`
	Revision    int          `json:"revision"`
	Title       string       `json:"title"`
	Tags        []string     `json:"tags"`
	ContentType *TypeVersion `json:"content_type"`
	CreatedAt   time.Time    `json:"created_at"`
	UpdatedAt   time.Time    `json:"updated_at"`
	ArchivedAt  *time.Time   `json:"archived_at,omitempty"`
}

// Item includes the content for one revision.
type Item struct {
	ItemSummary
	Content Content `json:"content"`
}

// Page contains a result set and an opaque cursor for the next page, if any.
type Page[Result any] struct {
	Items      []Result `json:"items"`
	NextCursor *string  `json:"next_cursor"`
}

// PageOptions selects a page. Limit zero uses the server default.
type PageOptions struct {
	Cursor string
	Limit  int
}

func (opts PageOptions) query() url.Values {
	query := numberQuery("limit", opts.Limit)
	if opts.Cursor != "" {
		query.Set("cursor", opts.Cursor)
	}
	return query
}

// ItemListOptions filters item listings. A nil Archived filter uses the server default.
type ItemListOptions struct {
	PageOptions
	Query         string
	Archived      *bool
	ContentTypeID string
}

// ListItems lists items and applies the supplied search and lifecycle filters.
func (client *Client) ListItems(ctx context.Context, opts ItemListOptions) (Page[ItemSummary], error) {
	query := opts.PageOptions.query()
	if opts.Query != "" {
		query.Set("q", opts.Query)
	}
	if opts.Archived != nil {
		query.Set("archived", strconv.FormatBool(*opts.Archived))
	}
	if opts.ContentTypeID != "" {
		query.Set("content_type_id", opts.ContentTypeID)
	}
	return send[Page[ItemSummary]](ctx, client, request{method: http.MethodGet, path: itemsPath, query: query})
}

// GetItem retrieves an item. Revision zero selects the current revision.
func (client *Client) GetItem(ctx context.Context, id string, revision int) (Item, error) {
	path, err := resource(itemsPath, id)
	if err != nil {
		return Item{}, err
	}
	return send[Item](ctx, client, request{method: http.MethodGet, path: path, query: numberQuery("revision", revision)})
}

// CreateItem captures content. A nonempty idempotency key makes a retry safe.
func (client *Client) CreateItem(ctx context.Context, item ItemInput, idempotencyKey string) (Item, error) {
	return send[Item](ctx, client, request{method: http.MethodPost, path: itemsPath, body: item.withTags(), idempotencyKey: idempotencyKey})
}

// ReviseItem replaces an item's content if its current revision matches.
func (client *Client) ReviseItem(ctx context.Context, id string, expectedRevision int, item ItemInput) (Item, error) {
	path, err := resource(itemsPath, id)
	if err != nil {
		return Item{}, err
	}
	body := struct {
		ExpectedRevision int       `json:"expected_revision"`
		Item             ItemInput `json:"item"`
	}{expectedRevision, item.withTags()}
	return send[Item](ctx, client, request{method: http.MethodPut, path: path, body: body})
}

// ArchiveItem archives an item.
func (client *Client) ArchiveItem(ctx context.Context, id string) (Item, error) {
	path, err := resource(itemsPath, id)
	if err != nil {
		return Item{}, err
	}
	return send[Item](ctx, client, request{method: http.MethodPost, path: path + "/archive"})
}

// RestoreItem removes the archived state from an item.
func (client *Client) RestoreItem(ctx context.Context, id string) (Item, error) {
	path, err := resource(itemsPath, id)
	if err != nil {
		return Item{}, err
	}
	return send[Item](ctx, client, request{method: http.MethodDelete, path: path + "/archive"})
}

// FieldType is the REST schema type of a content field.
type FieldType string

const (
	FieldText      FieldType = "text"
	FieldNumber    FieldType = "number"
	FieldBoolean   FieldType = "boolean"
	FieldChoice    FieldType = "choice"
	FieldReference FieldType = "reference"
)

// Field describes a property in a content type schema.
type Field struct {
	Key      string    `json:"key"`
	Type     FieldType `json:"type"`
	Required bool      `json:"required,omitempty"`
	Choices  []string  `json:"choices,omitempty"`
}

// ContentTypeInput describes a new schema or a replacement for an existing schema.
type ContentTypeInput struct {
	Name   string  `json:"name"`
	Fields []Field `json:"fields"`
}

func (schema ContentTypeInput) withFields() ContentTypeInput {
	if schema.Fields == nil {
		schema.Fields = []Field{}
	}
	return schema
}

// ContentTypeSummary identifies a content type in a listing.
type ContentTypeSummary struct {
	TypeVersion
	Name      string    `json:"name"`
	CreatedAt time.Time `json:"created_at"`
}

// ContentType includes the fields for one schema version.
type ContentType struct {
	ContentTypeSummary
	Fields []Field `json:"fields"`
}

// ListContentTypes lists available content types.
func (client *Client) ListContentTypes(ctx context.Context, opts PageOptions) (Page[ContentTypeSummary], error) {
	return send[Page[ContentTypeSummary]](ctx, client, request{method: http.MethodGet, path: contentTypesPath, query: opts.query()})
}

// GetContentType retrieves a schema. Version zero selects the current schema.
func (client *Client) GetContentType(ctx context.Context, id string, version int) (ContentType, error) {
	path, err := resource(contentTypesPath, id)
	if err != nil {
		return ContentType{}, err
	}
	return send[ContentType](ctx, client, request{method: http.MethodGet, path: path, query: numberQuery("version", version)})
}

// CreateContentType creates the first version of a content type.
func (client *Client) CreateContentType(ctx context.Context, schema ContentTypeInput) (ContentType, error) {
	return send[ContentType](ctx, client, request{method: http.MethodPost, path: contentTypesPath, body: schema.withFields()})
}

// ReviseContentType updates the schema if its current version matches.
func (client *Client) ReviseContentType(ctx context.Context, id string, expectedVersion int, schema ContentTypeInput) (ContentType, error) {
	path, err := resource(contentTypesPath, id)
	if err != nil {
		return ContentType{}, err
	}
	body := struct {
		ExpectedVersion int              `json:"expected_version"`
		Schema          ContentTypeInput `json:"schema"`
	}{expectedVersion, schema.withFields()}
	return send[ContentType](ctx, client, request{method: http.MethodPut, path: path, body: body})
}

func numberQuery(key string, value int) url.Values {
	query := make(url.Values)
	if value != 0 {
		query.Set(key, strconv.Itoa(value))
	}
	return query
}
