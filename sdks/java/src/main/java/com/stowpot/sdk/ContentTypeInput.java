package com.stowpot.sdk;

import java.util.List;
import java.util.Objects;

/** A content type schema to create or revise. */
public record ContentTypeInput(String name, List<Field> fields) {
    public ContentTypeInput {
        Objects.requireNonNull(name);
        fields = List.copyOf(fields);
    }
}
