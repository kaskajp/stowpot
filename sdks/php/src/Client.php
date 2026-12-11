<?php

declare(strict_types=1);

namespace Stowpot;

final class Client
{
    private readonly string $origin;
    private readonly string $token;

    public function __construct(string $baseUrl, string $token, private readonly int $timeoutMs = 10000)
    {
        $url = parse_url($baseUrl);
        $host = strtolower($url['host'] ?? '');
        $scheme = strtolower($url['scheme'] ?? '');
        $loopback = in_array($host, ['localhost', '127.0.0.1', '[::1]'], true);
        if ($host === '' || ($scheme !== 'https' && !($scheme === 'http' && $loopback))
            || isset($url['user']) || isset($url['pass'])
            || isset($url['query']) || isset($url['fragment'])
            || !in_array($url['path'] ?? '', ['', '/'], true)) {
            throw new \InvalidArgumentException('baseUrl must be an HTTPS origin or an HTTP loopback origin');
        }
        if (trim($token) === '' || preg_match('/[\r\n]/', $token)) {
            throw new \InvalidArgumentException('a Stowpot token is required');
        }
        if ($timeoutMs < 1 || $timeoutMs > 300000) {
            throw new \InvalidArgumentException('timeoutMs must be between 1 and 300000');
        }
        $this->origin = rtrim($baseUrl, '/');
        $this->token = trim($token);
    }

    public function listItems(
        ?string $cursor = null, ?int $limit = null, ?string $q = null,
        ?bool $archived = null, ?string $contentTypeId = null
    ): array {
        return $this->request('GET', '/v1/items', query: [
            'cursor' => $cursor, 'limit' => $limit, 'q' => $q,
            'archived' => $archived === null ? null : ($archived ? 'true' : 'false'),
            'content_type_id' => $contentTypeId,
        ]);
    }

    public function getItem(string $id, ?int $revision = null): array
    {
        return $this->request('GET', self::resource('/v1/items', $id), query: ['revision' => $revision]);
    }

    public function createItem(array $item, ?string $idempotencyKey = null): array
    {
        return $this->request('POST', '/v1/items', body: $item, idempotencyKey: $idempotencyKey);
    }

    public function reviseItem(string $id, int $expectedRevision, array $item): array
    {
        return $this->request('PUT', self::resource('/v1/items', $id), body: [
            'expected_revision' => $expectedRevision, 'item' => $item,
        ]);
    }

    public function archiveItem(string $id): array
    {
        return $this->request('POST', self::resource('/v1/items', $id) . '/archive');
    }

    public function restoreItem(string $id): array
    {
        return $this->request('DELETE', self::resource('/v1/items', $id) . '/archive');
    }

    public function listContentTypes(?string $cursor = null, ?int $limit = null): array
    {
        return $this->request('GET', '/v1/content-types', query: ['cursor' => $cursor, 'limit' => $limit]);
    }

    public function getContentType(string $id, ?int $version = null): array
    {
        return $this->request('GET', self::resource('/v1/content-types', $id), query: ['version' => $version]);
    }

    public function createContentType(array $schema): array
    {
        return $this->request('POST', '/v1/content-types', body: $schema);
    }

    public function reviseContentType(string $id, int $expectedVersion, array $schema): array
    {
        return $this->request('PUT', self::resource('/v1/content-types', $id), body: [
            'expected_version' => $expectedVersion, 'schema' => $schema,
        ]);
    }

    private static function resource(string $path, string $id): string
    {
        if (!preg_match('/\A[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}\z/i', $id)) {
            throw new \InvalidArgumentException('resource ID must be a UUID');
        }
        return $path . '/' . $id;
    }

    private function request(
        string $method, string $path, array $query = [], ?array $body = null, ?string $idempotencyKey = null
    ): array {
        $query = http_build_query($query, '', '&', PHP_QUERY_RFC3986);
        $url = $this->origin . $path . ($query === '' ? '' : '?' . $query);
        $headers = ['Authorization: Bearer ' . $this->token, 'Accept: application/json'];
        $curl = curl_init($url);
        if ($curl === false) {
            throw new \RuntimeException('Could not initialize cURL');
        }
        $options = [
            CURLOPT_CUSTOMREQUEST => $method, CURLOPT_RETURNTRANSFER => true,
            CURLOPT_FOLLOWLOCATION => false, CURLOPT_PROXY => '', CURLOPT_TIMEOUT_MS => $this->timeoutMs,
        ];
        if ($body !== null) {
            $headers[] = 'Content-Type: application/json';
            $options[CURLOPT_POSTFIELDS] = json_encode($body, JSON_THROW_ON_ERROR);
        }
        if ($idempotencyKey !== null) {
            if (preg_match('/[\r\n]/', $idempotencyKey)) {
                throw new \InvalidArgumentException('invalid idempotency key');
            }
            $headers[] = 'Idempotency-Key: ' . $idempotencyKey;
        }
        $options[CURLOPT_HTTPHEADER] = $headers;
        curl_setopt_array($curl, $options);
        $response = curl_exec($curl);
        if ($response === false) {
            throw new \RuntimeException('Stowpot connection failed: ' . curl_error($curl));
        }
        $status = curl_getinfo($curl, CURLINFO_RESPONSE_CODE);
        if ($status < 200 || $status >= 300) {
            $details = json_decode($response, true)['error'] ?? null;
            throw new StowpotError($status, is_array($details) ? $details : []);
        }
        return json_decode($response, true, flags: JSON_THROW_ON_ERROR);
    }
}
