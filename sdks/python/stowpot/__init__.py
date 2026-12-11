"""A synchronous client for the Stowpot REST API."""

import json
from urllib.error import HTTPError
from urllib.parse import urlencode, urlsplit
from urllib.request import HTTPRedirectHandler, ProxyHandler, Request, build_opener
from uuid import UUID

__all__ = ["Stowpot", "StowpotError"]


class StowpotError(Exception):
    """An API error including the HTTP status and Stowpot's machine-readable code."""

    def __init__(self, status, details=None):
        details = details or {}
        super().__init__(details.get("message") or f"Stowpot returned HTTP {status}")
        self.status = status
        self.code = details.get("code")
        self.field = details.get("field")


class _NoRedirects(HTTPRedirectHandler):
    def redirect_request(self, request, response, code, message, headers, url):
        return None


class Stowpot:
    """A server-side client using a scoped Stowpot bearer credential."""

    def __init__(self, *, base_url, token, timeout=10):
        address = urlsplit(base_url)
        loopback = address.hostname in {"localhost", "127.0.0.1", "::1"}
        if ((address.scheme != "https" and not (loopback and address.scheme == "http"))
                or not address.hostname or address.username is not None
                or address.path not in ("", "/") or address.query or address.fragment):
            raise ValueError("base_url must be an HTTPS origin or an HTTP loopback origin")
        if not isinstance(token, str) or not token.strip():
            raise ValueError("a Stowpot token is required")
        if not 0 < timeout <= 300:
            raise ValueError("timeout must be positive and at most 300 seconds")
        self._origin = base_url.rstrip("/")
        self._token = token.strip()
        self._timeout = timeout
        self._opener = build_opener(ProxyHandler({}), _NoRedirects())

    def list_items(self, *, cursor=None, limit=None, q=None, archived=None, content_type_id=None):
        return self._request("GET", "/v1/items", query={
            "cursor": cursor, "limit": limit, "q": q, "archived": archived,
            "content_type_id": content_type_id,
        })

    def get_item(self, item_id, *, revision=None):
        return self._request("GET", _resource("/v1/items", item_id), query={"revision": revision})

    def create_item(self, item, *, idempotency_key=None):
        return self._request("POST", "/v1/items", body=item, idempotency_key=idempotency_key)

    def revise_item(self, item_id, expected_revision, item):
        return self._request("PUT", _resource("/v1/items", item_id), body={
            "expected_revision": expected_revision, "item": item,
        })

    def archive_item(self, item_id):
        return self._request("POST", _resource("/v1/items", item_id) + "/archive")

    def restore_item(self, item_id):
        return self._request("DELETE", _resource("/v1/items", item_id) + "/archive")

    def list_content_types(self, *, cursor=None, limit=None):
        return self._request("GET", "/v1/content-types", query={"cursor": cursor, "limit": limit})

    def get_content_type(self, type_id, *, version=None):
        return self._request("GET", _resource("/v1/content-types", type_id), query={"version": version})

    def create_content_type(self, schema):
        return self._request("POST", "/v1/content-types", body=schema)

    def revise_content_type(self, type_id, expected_version, schema):
        return self._request("PUT", _resource("/v1/content-types", type_id), body={
            "expected_version": expected_version, "schema": schema,
        })

    def _request(self, method, path, *, query=None, body=None, idempotency_key=None):
        values = {key: str(value).lower() if isinstance(value, bool) else value
                  for key, value in (query or {}).items() if value is not None}
        url = self._origin + path + ("?" + urlencode(values) if values else "")
        data = json.dumps(body, allow_nan=False).encode() if body is not None else None
        headers = {"Authorization": f"Bearer {self._token}", "Accept": "application/json"}
        if data is not None:
            headers["Content-Type"] = "application/json"
        if idempotency_key is not None:
            headers["Idempotency-Key"] = idempotency_key
        request = Request(url, data=data, headers=headers, method=method)
        try:
            with self._opener.open(request, timeout=self._timeout) as response:
                return json.load(response)
        except HTTPError as error:
            status = error.code
            with error:
                try:
                    envelope = json.load(error)
                except (ValueError, UnicodeError):
                    envelope = {}
            details = envelope.get("error") if isinstance(envelope, dict) else None
            raise StowpotError(status, details if isinstance(details, dict) else None) from None


def _resource(path, resource_id):
    return f"{path}/{UUID(str(resource_id))}"
