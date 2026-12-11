defmodule Stowpot do
  @moduledoc """
  A server-side client for the Stowpot REST API.

  Response maps use string keys. API errors are returned as
  `{:error, %Stowpot.Error{}}`; transport errors are returned separately.
  """

  alias Stowpot.Error

  @items "/v1/items"
  @content_types "/v1/content-types"
  @uuid ~r/\A[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}\z/i
  @loopback ["localhost", "127.0.0.1", "::1"]

  @enforce_keys [:request]
  @derive {Inspect, except: [:request]}
  defstruct [:request]

  @opaque t :: %__MODULE__{request: Req.Request.t()}
  @type result :: {:ok, map()} | {:error, Error.t() | Exception.t() | atom()}

  @doc "Creates a client for an HTTPS origin or an HTTP loopback origin."
  @spec new(String.t(), String.t()) :: {:ok, t()} | {:error, :invalid_origin | :invalid_token}
  def new(base_url, token) do
    with {:ok, origin} <- origin(base_url),
         {:ok, token} <- token(token) do
      request =
        Req.new(
          base_url: URI.to_string(origin),
          headers: [{"authorization", "Bearer " <> token}, {"accept", "application/json"}],
          finch: [
            pool_timeout: 5_000,
            receive_timeout: 10_000,
            conn_opts: [
              transport_opts: [timeout: 5_000, inet6: String.contains?(origin.host, ":")]
            ]
          ],
          redirect: false,
          retry: false
        )

      {:ok, %__MODULE__{request: request}}
    end
  end

  @doc "Lists items with optional search, pagination, content type, and archive filters."
  @spec list_items(t(), keyword()) :: result()
  def list_items(client, options \\ []) do
    params =
      Keyword.take(options, [:cursor, :limit, :q, :archived, :content_type_id])

    request(client, :get, @items, params: without_nil(params))
  end

  @doc "Reads an item's latest revision or a specific earlier revision."
  @spec get_item(t(), String.t(), keyword()) :: result()
  def get_item(client, id, options \\ []) do
    with {:ok, path} <- resource(@items, id) do
      request(client, :get, path, params: without_nil(Keyword.take(options, [:revision])))
    end
  end

  @doc "Creates an item with an optional idempotency key."
  @spec create_item(t(), map(), keyword()) :: result()
  def create_item(client, item, options \\ []) do
    with {:ok, key} <- idempotency_key(Keyword.get(options, :idempotency_key)) do
      headers = if key, do: [{"idempotency-key", key}], else: []
      request(client, :post, @items, json: item, headers: headers)
    end
  end

  @doc "Replaces an item when its current revision matches the expected revision."
  @spec revise_item(t(), String.t(), pos_integer(), map()) :: result()
  def revise_item(client, id, expected_revision, item) do
    with {:ok, path} <- resource(@items, id) do
      request(client, :put, path, json: %{expected_revision: expected_revision, item: item})
    end
  end

  @doc "Archives an item while keeping its history."
  @spec archive_item(t(), String.t()) :: result()
  def archive_item(client, id) do
    with {:ok, path} <- resource(@items, id) do
      request(client, :post, path <> "/archive")
    end
  end

  @doc "Restores an item to active lists and search."
  @spec restore_item(t(), String.t()) :: result()
  def restore_item(client, id) do
    with {:ok, path} <- resource(@items, id) do
      request(client, :delete, path <> "/archive")
    end
  end

  @doc "Lists content types with optional pagination."
  @spec list_content_types(t(), keyword()) :: result()
  def list_content_types(client, options \\ []) do
    request(client, :get, @content_types,
      params: without_nil(Keyword.take(options, [:cursor, :limit]))
    )
  end

  @doc "Reads the current content type schema or a specific earlier version."
  @spec get_content_type(t(), String.t(), keyword()) :: result()
  def get_content_type(client, id, options \\ []) do
    with {:ok, path} <- resource(@content_types, id) do
      request(client, :get, path, params: without_nil(Keyword.take(options, [:version])))
    end
  end

  @doc "Creates a content type with its first schema version."
  @spec create_content_type(t(), map()) :: result()
  def create_content_type(client, schema) do
    request(client, :post, @content_types, json: schema)
  end

  @doc "Creates a schema version when the expected current version matches."
  @spec revise_content_type(t(), String.t(), pos_integer(), map()) :: result()
  def revise_content_type(client, id, expected_version, schema) do
    with {:ok, path} <- resource(@content_types, id) do
      request(client, :put, path, json: %{expected_version: expected_version, schema: schema})
    end
  end

  defp request(%__MODULE__{request: request}, method, path, options \\ []) do
    case Req.request(request, [method: method, url: path] ++ options) do
      {:ok, %{status: status, body: body}} when status in 200..299 and is_map(body) ->
        {:ok, body}

      {:ok, %{status: status}} when status in 200..299 ->
        {:error, :invalid_response}

      {:ok, %{status: status, body: body}} ->
        {:error, api_error(status, body)}

      {:error, reason} ->
        {:error, reason}
    end
  end

  defp api_error(status, %{"error" => error}) when is_map(error) do
    %Error{
      status: status,
      code: text(error["code"]),
      field: text(error["field"]),
      message: text(error["message"]) || "Stowpot returned HTTP #{status}"
    }
  end

  defp api_error(status, _),
    do: %Error{status: status, message: "Stowpot returned HTTP #{status}"}

  defp text(value) when is_binary(value), do: value
  defp text(_), do: nil

  defp origin(base_url) when is_binary(base_url) do
    with {:ok,
          %URI{
            scheme: scheme,
            host: host,
            port: port,
            path: path,
            userinfo: nil,
            query: nil,
            fragment: nil
          } = uri}
         when is_binary(host) and host != "" and port in 1..65_535 and path in [nil, "", "/"] <-
           URI.new(base_url),
         true <- scheme == "https" or (scheme == "http" and String.downcase(host) in @loopback) do
      {:ok, %{uri | path: nil}}
    else
      _ -> {:error, :invalid_origin}
    end
  end

  defp origin(_), do: {:error, :invalid_origin}

  defp token(value) when is_binary(value) do
    token = String.trim(value)
    if Regex.match?(~r/\A[!-~]+\z/, token), do: {:ok, token}, else: {:error, :invalid_token}
  end

  defp token(_), do: {:error, :invalid_token}

  defp idempotency_key(nil), do: {:ok, nil}

  defp idempotency_key(value) when is_binary(value) do
    if Regex.match?(~r/\A[!-~]{1,128}\z/, value),
      do: {:ok, value},
      else: {:error, :invalid_idempotency_key}
  end

  defp idempotency_key(_), do: {:error, :invalid_idempotency_key}

  defp resource(path, id) when is_binary(id) do
    if Regex.match?(@uuid, id),
      do: {:ok, path <> "/" <> String.downcase(id)},
      else: {:error, :invalid_id}
  end

  defp resource(_, _), do: {:error, :invalid_id}

  defp without_nil(params), do: Enum.reject(params, fn {_key, value} -> is_nil(value) end)
end
