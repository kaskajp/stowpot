# Stowpot Phoenix blog starter

This Phoenix app serves posts from Stowpot using the [Elixir SDK on Hex](https://hex.pm/packages/stowpot).

## Set up the blog in Stowpot

Use the [Blog recipe](https://stowpot.com/recipes/blog) to create the **Blog Draft** and **Blog Post** content types. Both use optional text fields named `body` and `summary`. Keep the Blog Post type ID. To publish a draft, change its content type to Blog Post in Stowpot.

## Run the site

With Elixir and Mix installed, set these variables on the machine running Phoenix.

| Name | Value |
| --- | --- |
| `STOWPOT_URL` | HTTPS CMS origin, or an HTTP loopback origin for local development |
| `STOWPOT_TOKEN` | Read-scoped Stowpot token |
| `STOWPOT_BLOG_TYPE_ID` | UUID of the Blog Post content type |
| `BLOG_TITLE` | Optional blog title |
| `BLOG_DESCRIPTION` | Optional one-line description |
| `PORT` | Optional port, default 3000 |
| `BLOG_BIND` | Optional listener IP, default `127.0.0.1` |

From the Stowpot repository root, run:

```sh
cd examples/phoenix-blog
mix deps.get
mix phx.server
```

Open [localhost:3000](http://127.0.0.1:3000). Phoenix keeps the read token on the server and fetches the latest published posts on each request. Bodies are displayed as text with paragraphs and line breaks.

To unpublish a post, move it back to Blog Draft or archive it. Its page returns 404. Publishing it again restores the same URL.
