export type Json = null | boolean | number | string | Json[] | { [key: string]: Json };
export type Content = { format: "markdown"; value: string } | { format: "json"; value: Json };
export interface TypeVersion { id: string; version: number }
export interface ItemInput { title: string; content: Content; tags?: string[]; content_type?: TypeVersion | null }
export interface ItemSummary {
  id: string;
  revision: number;
  title: string;
  tags: string[];
  content_type: TypeVersion | null;
  created_at: string;
  updated_at: string;
  archived_at?: string;
}
export interface Item extends ItemSummary { content: Content }
export interface Page<T> { items: T[]; next_cursor: string | null }
export interface PageOptions { cursor?: string; limit?: number }
export interface ItemListOptions extends PageOptions { q?: string; archived?: boolean; contentTypeId?: string }
export interface Field { key: string; type: "text" | "number" | "boolean" | "choice" | "reference"; required?: boolean; choices?: string[] }
export interface TypeInput { name: string; fields: Field[] }
export interface ContentTypeSummary extends TypeVersion { name: string; created_at: string }
export interface ContentType extends ContentTypeSummary { fields: Field[] }
interface ClientOptions { baseUrl: string | URL; token: string; timeoutMs?: number }
interface ErrorDetails { message?: string; code?: string; field?: string }
interface RequestOptions {
  query?: Record<string, string | number | boolean | null | undefined>;
  body?: ItemInput | TypeInput | { expected_revision: number; item: ItemInput } | { expected_version: number; schema: TypeInput };
  idempotencyKey?: string;
}

/** A response error from Stowpot. Network failures are reported separately by fetch. */
export class StowpotError extends Error {
  readonly status: number;
  readonly code?: string;
  readonly field?: string;

  constructor(status: number, details: ErrorDetails = {}) {
    super(details.message ?? `Stowpot returned HTTP ${status}`);
    this.name = "StowpotError";
    this.status = status;
    this.code = details.code;
    this.field = details.field;
  }
}

/** A server-side client for the Stowpot REST API. */
export class Stowpot {
  readonly #origin: string;
  readonly #token: string;
  readonly #timeoutMs: number;

  constructor({ baseUrl, token, timeoutMs = 10_000 }: ClientOptions) {
    const url = new URL(baseUrl);
    const loopback = ["localhost", "127.0.0.1", "[::1]"].includes(url.hostname);
    if ((url.protocol !== "https:" && !(loopback && url.protocol === "http:")) ||
        url.username || url.password || url.pathname !== "/" || url.search || url.hash) {
      throw new TypeError("baseUrl must be an HTTPS origin or an HTTP loopback origin");
    }
    if (typeof token !== "string" || !token.trim()) throw new TypeError("a Stowpot token is required");
    if (!Number.isInteger(timeoutMs) || timeoutMs < 1 || timeoutMs > 300_000) {
      throw new TypeError("timeoutMs must be between 1 and 300000");
    }
    this.#origin = url.origin;
    this.#token = token.trim();
    this.#timeoutMs = timeoutMs;
  }

  listItems({ cursor, limit, q, archived, contentTypeId }: ItemListOptions = {}): Promise<Page<ItemSummary>> {
    return this.#request("GET", "/v1/items", { query: { cursor, limit, q, archived, content_type_id: contentTypeId } });
  }

  getItem(id: string, { revision }: { revision?: number } = {}): Promise<Item> {
    return this.#request("GET", resource("/v1/items", id), { query: { revision } });
  }

  createItem(item: ItemInput, { idempotencyKey }: { idempotencyKey?: string } = {}): Promise<Item> {
    return this.#request("POST", "/v1/items", { body: item, idempotencyKey });
  }

  reviseItem(id: string, expectedRevision: number, item: ItemInput): Promise<Item> {
    return this.#request("PUT", resource("/v1/items", id), { body: { expected_revision: expectedRevision, item } });
  }

  archiveItem(id: string): Promise<Item> {
    return this.#request("POST", resource("/v1/items", id) + "/archive");
  }

  restoreItem(id: string): Promise<Item> {
    return this.#request("DELETE", resource("/v1/items", id) + "/archive");
  }

  listContentTypes({ cursor, limit }: PageOptions = {}): Promise<Page<ContentTypeSummary>> {
    return this.#request("GET", "/v1/content-types", { query: { cursor, limit } });
  }

  getContentType(id: string, { version }: { version?: number } = {}): Promise<ContentType> {
    return this.#request("GET", resource("/v1/content-types", id), { query: { version } });
  }

  createContentType(schema: TypeInput): Promise<ContentType> {
    return this.#request("POST", "/v1/content-types", { body: schema });
  }

  reviseContentType(id: string, expectedVersion: number, schema: TypeInput): Promise<ContentType> {
    return this.#request("PUT", resource("/v1/content-types", id), { body: { expected_version: expectedVersion, schema } });
  }

  async #request<T>(method: string, path: string, { query = {}, body, idempotencyKey }: RequestOptions = {}): Promise<T> {
    const url = new URL(path, this.#origin);
    for (const [key, value] of Object.entries(query)) {
      if (value !== undefined && value !== null) url.searchParams.set(key, String(value));
    }
    const headers: Record<string, string> = { Authorization: `Bearer ${this.#token}`, Accept: "application/json" };
    if (body !== undefined) headers["Content-Type"] = "application/json";
    if (idempotencyKey !== undefined) headers["Idempotency-Key"] = idempotencyKey;
    const response = await fetch(url, {
      method, headers, body: body === undefined ? undefined : JSON.stringify(body),
      redirect: "error", signal: AbortSignal.timeout(this.#timeoutMs)
    });
    if (!response.ok) {
      const envelope = await response.json().catch(() => undefined) as { error?: ErrorDetails } | undefined;
      throw new StowpotError(response.status, envelope?.error ?? {});
    }
    return await response.json() as T;
  }
}

function resource(path: string, id: string): string {
  if (typeof id !== "string" || !/^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i.test(id)) {
    throw new TypeError("resource ID must be a UUID");
  }
  return `${path}/${id}`;
}
