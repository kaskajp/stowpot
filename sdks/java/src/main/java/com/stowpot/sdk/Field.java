package com.stowpot.sdk;

import com.fasterxml.jackson.annotation.JsonProperty;
import java.util.List;
import java.util.Objects;

/** One field in a content type schema. */
public record Field(String key, Type type, boolean required, List<String> choices) {
    public Field {
        Objects.requireNonNull(key);
        Objects.requireNonNull(type);
        if (choices != null) {
            choices = List.copyOf(choices);
        }
    }

    /** Creates a field without enumerated choices. */
    public Field(String key, Type type, boolean required) {
        this(key, type, required, null);
    }

    /** Supported Stowpot field types. */
    public enum Type {
        @JsonProperty("text") TEXT,
        @JsonProperty("number") NUMBER,
        @JsonProperty("boolean") BOOLEAN,
        @JsonProperty("choice") CHOICE,
        @JsonProperty("reference") REFERENCE
    }
}
