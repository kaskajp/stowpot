package com.stowpot.sdk;

import java.util.List;
import java.util.Optional;
import java.util.UUID;

/** A page of results with the cursor, if any, for the next page. */
public record Page<T>(List<T> items, UUID nextCursor) {
    public Page {
        items = List.copyOf(items);
    }

    /** Provides the continuation cursor when there are more results. */
    public Optional<UUID> continuation() {
        return Optional.ofNullable(nextCursor);
    }
}
