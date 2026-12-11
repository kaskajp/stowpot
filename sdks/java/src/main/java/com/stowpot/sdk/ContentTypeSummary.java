package com.stowpot.sdk;

import java.time.OffsetDateTime;
import java.util.UUID;

/** A content type and the current version shown in a listing. */
public record ContentTypeSummary(UUID id, int version, String name, OffsetDateTime createdAt) {
}
