package com.stowpot.sdk;

import com.fasterxml.jackson.databind.JsonNode;
import com.fasterxml.jackson.databind.node.TextNode;
import java.util.Objects;

/** The Markdown or JSON body of an item. */
public record Content(String format, JsonNode value) {
    public Content {
        Objects.requireNonNull(format);
        Objects.requireNonNull(value);
    }

    /** Creates Markdown content from text. */
    public static Content markdown(String value) {
        return new Content("markdown", TextNode.valueOf(value));
    }

    /** Creates JSON content, including JSON null. */
    public static Content json(JsonNode value) {
        return new Content("json", value);
    }
}
