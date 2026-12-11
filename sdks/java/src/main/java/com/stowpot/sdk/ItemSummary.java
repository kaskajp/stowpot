package com.stowpot.sdk;

import java.time.OffsetDateTime;
import java.util.List;
import java.util.UUID;

/** Metadata returned in an item listing. */
public record ItemSummary(
        UUID id, int revision, String title, List<String> tags, TypeVersion contentType,
        OffsetDateTime createdAt, OffsetDateTime updatedAt, OffsetDateTime archivedAt) {
    public ItemSummary {
        tags = List.copyOf(tags);
    }
}
