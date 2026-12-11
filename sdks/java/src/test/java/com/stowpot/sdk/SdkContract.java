package com.stowpot.sdk;

import com.fasterxml.jackson.databind.node.JsonNodeFactory;
import java.io.IOException;
import java.net.HttpURLConnection;
import java.util.List;
import java.util.UUID;

public final class SdkContract {
    public static void main(String[] args) throws IOException, InterruptedException {
        if (args.length == 1 && args[0].equals("--live")) {
            verifyLive();
            return;
        }
        if (args.length != 2) {
            throw new IllegalArgumentException("Expected a fixture origin and item ID.");
        }

        var client = new StowpotClient(args[0], "fixture");
        client.listItems(new ItemListOptions(new PageOptions(null, 5), "desk lamp", ItemListOptions.ArchiveFilter.ACTIVE, null));
        var note = new ItemInput("Desk lamp", Content.markdown("In the study"));
        Item created = client.createItem(note, "lamp-1");
        require(created.id().equals(UUID.fromString(args[1])), "CreateItem returned the wrong ID.");
        try {
            client.reviseItem(created.id(), 1, note);
        } catch (StowpotException failure) {
            require(failure.status() == HttpURLConnection.HTTP_CONFLICT && failure.code().orElse("").equals("conflict"),
                    "The client did not preserve the conflict status and code.");
            return;
        }
        throw new IllegalStateException("The fixture accepted a stale revision.");
    }

    private static void verifyLive() throws IOException, InterruptedException {
        var client = new StowpotClient(setting("STOWPOT_URL"), setting("STOWPOT_TOKEN"));
        var serial = new Field("serial", Field.Type.TEXT, true);
        var schema = new ContentTypeInput("JVM inventory", List.of(serial));
        ContentType type = client.createContentType(schema);
        var listed = client.listContentTypes(PageOptions.DEFAULT);
        require(listed.items().stream().anyMatch(entry -> entry.id().equals(type.id())), "The new type was missing.");
        require(client.getContentType(type.id(), 1).fields().get(0).equals(serial), "The original schema was lost.");
        var newSchema = new ContentTypeInput(schema.name(), List.of(serial, new Field("location", Field.Type.TEXT, false)));
        require(client.reviseContentType(type.id(), 1, newSchema).version() == 2, "The type version did not advance.");

        var json = Content.json(JsonNodeFactory.instance.objectNode().put("serial", "J-1"));
        var item = new ItemInput("JVM fixture camera", json, List.of(), type.reference());
        Item created = client.createItem(item, "jvm-camera");
        Item repeated = client.createItem(item, "jvm-camera");
        require(created.id().equals(repeated.id()) && repeated.revision() == 1, "The retries produced different items.");
        var replacement = new ItemInput("Revised JVM fixture camera", json, List.of(), type.reference());
        require(client.reviseItem(created.id(), 1, replacement).revision() == 2, "The item revision did not advance.");
        Item history = client.getItem(created.id(), 1);
        require(history.title().equals(item.title()) && history.content().value().path("serial").asText().equals("J-1"),
                "The original revision or its typed JSON was lost.");
        require(client.archiveItem(created.id()).archivedAt() != null, "Archive state didn't change.");
        var archived = client.listItems(new ItemListOptions(PageOptions.DEFAULT, "camera", ItemListOptions.ArchiveFilter.ARCHIVED, type.id()));
        require(archived.items().size() == 1 && archived.items().get(0).id().equals(created.id()), "Archived search missed the item.");
        require(client.restoreItem(created.id()).archivedAt() == null, "Restore kept the archive state.");

        System.out.println("JVM SDK passed typed content, idempotency, revisions, archive, and restore.");
    }

    private static String setting(String name) {
        String value = System.getenv(name);
        if (value == null || value.isBlank()) {
            throw new IllegalStateException("Set " + name + ".");
        }
        return value;
    }

    private static void require(boolean valid, String message) {
        if (!valid) {
            throw new IllegalStateException(message);
        }
    }
}
