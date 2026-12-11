# Stowpot JVM SDK

Use the same Java 17+ artifact, `com.stowpot:stowpot-client`, from Java or Kotlin. The client supports item and content type operations, pagination, optimistic revisions, archive and restore, and idempotent item creation.

Store `STOWPOT_URL` and a scoped `STOWPOT_TOKEN` in the server environment. Use a read-scoped token for both examples.

## Install

In Maven, add this dependency to your `pom.xml`.

```xml
<dependency>
  <groupId>com.stowpot</groupId>
  <artifactId>stowpot-client</artifactId>
  <version>0.1.0</version>
</dependency>
```

In Gradle, use `mavenCentral()` and add this dependency to `build.gradle.kts`.

```kotlin
implementation("com.stowpot:stowpot-client:0.1.0")
```

## Run the examples

Run the Java example with Maven from this directory.

```sh
mvn -f examples/java/pom.xml compile exec:java
```

Run the Kotlin example with Gradle 9.8.1 from this directory.

```sh
gradle -p examples/kotlin run
```

Each example lists the most recent item titles. Use `page.continuation()` to retrieve a cursor for the next page. `StowpotException` exposes the HTTP status and any API error code and field. Transport errors and interruptions propagate separately.
