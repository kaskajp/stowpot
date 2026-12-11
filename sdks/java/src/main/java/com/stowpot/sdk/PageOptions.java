package com.stowpot.sdk;

import java.util.UUID;

/** Pagination options. A null cursor starts at the first page and a zero limit uses the server default. */
public record PageOptions(UUID cursor, int limit) {
    public static final PageOptions DEFAULT = new PageOptions(null, 0);
}
