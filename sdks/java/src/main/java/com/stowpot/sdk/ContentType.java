package com.stowpot.sdk;

import java.time.OffsetDateTime;
import java.util.List;
import java.util.UUID;

/** The fields and metadata for one content type version. */
public record ContentType(UUID id, int version, String name, OffsetDateTime createdAt, List<Field> fields) {
    public ContentType {
        fields = List.copyOf(fields);
    }

    /** Returns the schema reference for a typed item. */
    public TypeVersion reference() {
        return new TypeVersion(id, version);
    }
}
