package com.stowpot.sdk;

import java.util.Objects;
import java.util.UUID;

/** The content type and schema version assigned to an item. */
public record TypeVersion(UUID id, int version) {
    public TypeVersion {
        Objects.requireNonNull(id);
        if (version < 1) {
            throw new IllegalArgumentException("The schema version must be positive.");
        }
    }
}
