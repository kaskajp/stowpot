<?php

declare(strict_types=1);

namespace Stowpot;

final class StowpotError extends \RuntimeException
{
    public readonly ?string $apiCode;
    public readonly ?string $field;

    public function __construct(public readonly int $status, array $details = [])
    {
        parent::__construct(is_string($details['message'] ?? null) ? $details['message'] : "Stowpot returned HTTP $status");
        $this->apiCode = is_string($details['code'] ?? null) ? $details['code'] : null;
        $this->field = is_string($details['field'] ?? null) ? $details['field'] : null;
    }
}
