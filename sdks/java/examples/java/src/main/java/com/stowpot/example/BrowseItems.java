package com.stowpot.example;

import com.stowpot.sdk.ItemListOptions;
import com.stowpot.sdk.PageOptions;
import com.stowpot.sdk.StowpotClient;
import java.io.IOException;

/** Lists the most recent items using the SDK from a Maven project. */
public final class BrowseItems {
    public static void main(String[] args) throws IOException, InterruptedException {
        var client = new StowpotClient(setting("STOWPOT_URL"), setting("STOWPOT_TOKEN"));
        var options = new ItemListOptions(new PageOptions(null, 20), "", ItemListOptions.ArchiveFilter.ACTIVE, null);
        client.listItems(options).items().forEach(item -> System.out.println(item.title()));
    }

    private static String setting(String name) {
        String value = System.getenv(name);
        if (value == null || value.isBlank()) {
            throw new IllegalStateException("Set " + name + ".");
        }
        return value;
    }
}
