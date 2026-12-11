require "json"
require "net/http"
require "uri"

module Stowpot
  class Error < StandardError
    attr_reader :status, :code, :field

    def initialize(status, details = {})
      super(details["message"] || "Stowpot returned HTTP #{status}")
      @status = status
      @code = details["code"]
      @field = details["field"]
    end
  end

  class Client
    UUID = /\A[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}\z/i

    def initialize(base_url:, token:, timeout: 10)
      @origin = URI.parse(base_url)
      loopback = %w[localhost 127.0.0.1 ::1].include?(@origin.hostname)
      unless (@origin.is_a?(URI::HTTPS) || (@origin.is_a?(URI::HTTP) && loopback)) &&
             @origin.host && @origin.userinfo.nil? && ["", "/"].include?(@origin.path) &&
             @origin.query.nil? && @origin.fragment.nil?
        raise ArgumentError, "base_url must be an HTTPS origin or an HTTP loopback origin"
      end
      if !token.is_a?(String) || token.strip.empty? || token.match?(/[\r\n]/)
        raise ArgumentError, "a Stowpot token is required"
      end
      raise ArgumentError, "timeout must be positive and at most 300 seconds" unless timeout.is_a?(Numeric) && timeout.positive? && timeout <= 300

      @token = token.strip
      @timeout = timeout
    end

    def list_items(cursor: nil, limit: nil, q: nil, archived: nil, content_type_id: nil)
      request(Net::HTTP::Get, "/v1/items", query: {
        cursor: cursor, limit: limit, q: q, archived: archived, content_type_id: content_type_id
      })
    end

    def get_item(id, revision: nil)
      request(Net::HTTP::Get, resource("/v1/items", id), query: { revision: revision })
    end

    def create_item(item, idempotency_key: nil)
      request(Net::HTTP::Post, "/v1/items", body: item, idempotency_key: idempotency_key)
    end

    def revise_item(id, expected_revision, item)
      request(Net::HTTP::Put, resource("/v1/items", id), body: { expected_revision: expected_revision, item: item })
    end

    def archive_item(id)
      request(Net::HTTP::Post, resource("/v1/items", id) + "/archive")
    end

    def restore_item(id)
      request(Net::HTTP::Delete, resource("/v1/items", id) + "/archive")
    end

    def list_content_types(cursor: nil, limit: nil)
      request(Net::HTTP::Get, "/v1/content-types", query: { cursor: cursor, limit: limit })
    end

    def get_content_type(id, version: nil)
      request(Net::HTTP::Get, resource("/v1/content-types", id), query: { version: version })
    end

    def create_content_type(schema)
      request(Net::HTTP::Post, "/v1/content-types", body: schema)
    end

    def revise_content_type(id, expected_version, schema)
      request(Net::HTTP::Put, resource("/v1/content-types", id), body: { expected_version: expected_version, schema: schema })
    end

    private

    def request(method, path, query: {}, body: nil, idempotency_key: nil)
      uri = @origin.dup
      uri.path = path
      fields = query.compact
      uri.query = URI.encode_www_form(fields) unless fields.empty?
      outgoing = method.new(uri)
      outgoing["Authorization"] = "Bearer #{@token}"
      outgoing["Accept"] = "application/json"
      outgoing["Idempotency-Key"] = idempotency_key if idempotency_key
      if body
        outgoing["Content-Type"] = "application/json"
        outgoing.body = JSON.generate(body)
      end
      response = Net::HTTP.start(uri.hostname, uri.port, nil, use_ssl: uri.scheme == "https",
        open_timeout: @timeout, read_timeout: @timeout, write_timeout: @timeout,
        max_retries: 0) { |http| http.request(outgoing) }
      return JSON.parse(response.body) if response.is_a?(Net::HTTPSuccess)

      raise Error.new(response.code.to_i, error_details(response.body))
    end

    def error_details(body)
      payload = JSON.parse(body)
      details = payload["error"] if payload.is_a?(Hash)
      details.is_a?(Hash) ? details : {}
    rescue JSON::ParserError
      {}
    end

    def resource(path, id)
      raise ArgumentError, "resource ID must be a UUID" unless id.is_a?(String) && UUID.match?(id)

      "#{path}/#{id}"
    end
  end
end
