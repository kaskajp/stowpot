package com.stowpot.sdk;

import java.time.OffsetDateTime;
import java.util.List;
import java.util.UUID;

/** An item revision with its content. */
public record Item(
        UUID id, int revision, String title, List<String> tags, TypeVersion contentType,
        OffsetDateTime createdAt, OffsetDateTime updatedAt, OffsetDateTime archivedAt, Content content) {
    public Item {
        tags = List.copyOf(tags);
    }
}
