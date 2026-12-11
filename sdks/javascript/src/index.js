/** A response error from Stowpot, including its machine-readable code and HTTP status. */
export class StowpotError extends Error {
  constructor(status, details = {}) {
    super(details.message ?? `Stowpot returned HTTP ${status}`);
    this.name = "StowpotError";
    this.status = status;
    this.code = details.code;
    this.field = details.field;
  }
}

/** A server-side client for the Stowpot REST API. */
export class Stowpot {
  #origin;
  #token;
  #timeoutMs;

  constructor({ baseUrl, token, timeoutMs = 10_000 }) {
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

  listItems({ cursor, limit, q, archived, contentTypeId } = {}) {
    return this.#request("GET", "/v1/items", { query: { cursor, limit, q, archived, content_type_id: contentTypeId } });
  }

  getItem(id, { revision } = {}) {
    return this.#request("GET", resource("/v1/items", id), { query: { revision } });
  }

  createItem(item, { idempotencyKey } = {}) {
    return this.#request("POST", "/v1/items", { body: item, idempotencyKey });
  }

  reviseItem(id, expectedRevision, item) {
    return this.#request("PUT", resource("/v1/items", id), { body: { expected_revision: expectedRevision, item } });
  }

  archiveItem(id) {
    return this.#request("POST", resource("/v1/items", id) + "/archive");
  }

  restoreItem(id) {
    return this.#request("DELETE", resource("/v1/items", id) + "/archive");
  }

  listContentTypes({ cursor, limit } = {}) {
    return this.#request("GET", "/v1/content-types", { query: { cursor, limit } });
  }

  getContentType(id, { version } = {}) {
    return this.#request("GET", resource("/v1/content-types", id), { query: { version } });
  }

  createContentType(schema) {
    return this.#request("POST", "/v1/content-types", { body: schema });
  }

  reviseContentType(id, expectedVersion, schema) {
    return this.#request("PUT", resource("/v1/content-types", id), { body: { expected_version: expectedVersion, schema } });
  }

  async #request(method, path, { query = {}, body, idempotencyKey } = {}) {
    const url = new URL(path, this.#origin);
    for (const [key, value] of Object.entries(query)) {
      if (value !== undefined && value !== null) url.searchParams.set(key, String(value));
    }
    const headers = { Authorization: `Bearer ${this.#token}`, Accept: "application/json" };
    if (body !== undefined) headers["Content-Type"] = "application/json";
    if (idempotencyKey !== undefined) headers["Idempotency-Key"] = idempotencyKey;
    const response = await fetch(url, {
      method, headers, body: body === undefined ? undefined : JSON.stringify(body),
      redirect: "error", signal: AbortSignal.timeout(this.#timeoutMs)
    });
    if (!response.ok) {
      const envelope = await response.json().catch(() => undefined);
      throw new StowpotError(response.status, envelope?.error ?? {});
    }
    return response.json();
  }
}

function resource(path, id) {
  if (typeof id !== "string" || !/^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i.test(id)) {
    throw new TypeError("resource ID must be a UUID");
  }
  return `${path}/${id}`;
}
