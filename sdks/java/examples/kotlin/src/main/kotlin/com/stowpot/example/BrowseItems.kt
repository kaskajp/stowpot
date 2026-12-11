package com.stowpot.example

import com.stowpot.sdk.ItemListOptions
import com.stowpot.sdk.PageOptions
import com.stowpot.sdk.StowpotClient

fun main() {
    val client = StowpotClient(setting("STOWPOT_URL"), setting("STOWPOT_TOKEN"))
    val options = ItemListOptions(PageOptions(null, 20), "", ItemListOptions.ArchiveFilter.ACTIVE, null)
    client.listItems(options).items().forEach { println(it.title()) }
}

private fun setting(name: String): String =
    System.getenv(name)?.takeIf(String::isNotBlank) ?: error("Set $name.")
