# Stowpot Vapor blog starter

This Swift app reads published posts from Stowpot through the Swift SDK. It uses the same content types as the [Node blog starter](../blog).

## Set up the blog in Stowpot

Use the [Blog recipe](https://stowpot.com/recipes/blog) to create the **Blog Draft** and **Blog Post** content types. Both use optional text fields named `body` and `summary`. Keep the Blog Post type ID. Create or edit content through Stowpot and publish a draft by changing its type to Blog Post.

## Run the site

Install Swift 6.4 or newer. Set these variables on the machine running Vapor.

| Name | Value |
| --- | --- |
| `STOWPOT_URL` | HTTPS CMS origin, or an HTTP loopback origin for local development |
| `STOWPOT_TOKEN` | Read-scoped Stowpot token |
| `STOWPOT_BLOG_TYPE_ID` | UUID of the Blog Post content type |
| `BLOG_TITLE` | Optional blog title |
| `BLOG_DESCRIPTION` | Optional one-line description |

From the Stowpot repository root, run:

```sh
swift run --package-path examples/vapor-blog StowpotVaporBlog serve --hostname 127.0.0.1 --port 3000
```

Open [localhost:3000](http://127.0.0.1:3000). Vapor keeps the read token in the server environment and fetches posts on each request. Post bodies are rendered as text with paragraphs and line breaks.

To unpublish a post, move it back to Blog Draft or archive it. Its page returns 404, and republishing to Blog Post restores the same URL.
