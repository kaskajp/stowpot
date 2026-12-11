package com.stowpot.sdk;

import java.util.List;
import java.util.Objects;

/** The complete content of a new item revision. */
public record ItemInput(String title, Content content, List<String> tags, TypeVersion contentType) {
    public ItemInput {
        Objects.requireNonNull(title);
        Objects.requireNonNull(content);
        tags = List.copyOf(tags);
    }

    /** Creates an untyped item without tags. */
    public ItemInput(String title, Content content) {
        this(title, content, List.of(), null);
    }
}
