package com.stowpot.sdk;

import java.util.Objects;
import java.util.UUID;

/** Filters an item listing. A null content type ID includes all content types. */
public record ItemListOptions(PageOptions page, String query, ArchiveFilter archive, UUID contentTypeId) {
    public static final ItemListOptions DEFAULT = new ItemListOptions(PageOptions.DEFAULT, "", ArchiveFilter.DEFAULT, null);

    public ItemListOptions {
        Objects.requireNonNull(page);
        Objects.requireNonNull(query);
        Objects.requireNonNull(archive);
    }

    /** Selects whether to send the archive filter. */
    public enum ArchiveFilter {
        DEFAULT,
        ACTIVE,
        ARCHIVED
    }
}
