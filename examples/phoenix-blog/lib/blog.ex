defmodule StowpotPhoenixBlog.Blog do
  use Phoenix.Controller, formats: [:html]

  def index(conn, _params) do
    blog = Application.fetch_env!(:stowpot_phoenix_blog, :blog)
    conn = fetch_query_params(conn)
    cursor = conn.query_params["cursor"]

    if is_nil(cursor) or StowpotPhoenixBlog.valid_id?(cursor) do
      case Stowpot.list_items(blog.client,
             cursor: cursor,
             content_type_id: blog.type_id,
             archived: false,
             limit: 12
           ) do
        {:ok, %{"items" => items} = page} when is_list(items) ->
          posts = Enum.filter(items, &published?(&1, blog.type_id))
          document(conn, blog, 200, blog.title, listing(blog, posts, page["next_cursor"]))

        _ ->
          notice(conn, blog, 503, "Blog unavailable")
      end
    else
      notice(conn, blog, 400, "Invalid page")
    end
  end

  def post(conn, %{"id" => id}) do
    blog = Application.fetch_env!(:stowpot_phoenix_blog, :blog)

    case Stowpot.get_item(blog.client, id) do
      {:ok, %{"content" => %{"format" => "json", "value" => fields}} = item}
      when is_map(fields) ->
        if published?(item, blog.type_id) do
          document(conn, blog, 200, item["title"], article(item["title"], fields))
        else
          notice(conn, blog, 404, "Post not found")
        end

      {:ok, _} ->
        notice(conn, blog, 404, "Post not found")

      {:error, %Stowpot.Error{status: 404}} ->
        notice(conn, blog, 404, "Post not found")

      {:error, :invalid_id} ->
        notice(conn, blog, 404, "Post not found")

      _ ->
        notice(conn, blog, 503, "Blog unavailable")
    end
  end

  defp published?(%{"content_type" => %{"id" => type_id}} = item, type_id),
    do: is_nil(item["archived_at"])

  defp published?(_, _), do: false

  defp listing(blog, posts, cursor) do
    content =
      if posts == [],
        do: "<p>No published posts yet.</p>",
        else: "<ol>#{Enum.map_join(posts, &row/1)}</ol>"

    older =
      if StowpotPhoenixBlog.valid_id?(cursor) do
        ~s(<a class="older" href="/?cursor=#{cursor}">Older posts <span aria-hidden="true">→</span></a>)
      else
        ""
      end

    """
    <section class="intro"><h1>#{escape(blog.title)}</h1><p>#{escape(blog.description)}</p></section>
    #{content}
    #{older}
    """
  end

  defp row(%{"id" => id, "title" => title, "created_at" => created}) do
    date = escape(String.slice(created, 0, 10))
    path = URI.encode(id, &URI.char_unreserved?/1)

    ~s(<li><time datetime="#{date}">#{date}</time><h2><a href="/posts/#{path}">#{escape(title)}</a></h2></li>)
  end

  defp article(title, fields) do
    summary = paragraph(fields["summary"], "lead")

    body =
      case fields["body"] do
        text when is_binary(text) ->
          text
          |> String.replace("\r\n", "\n")
          |> String.split("\n\n", trim: true)
          |> Enum.map_join(fn part ->
            "<p>#{part |> escape() |> String.replace("\n", "<br>")}</p>"
          end)

        _ ->
          ""
      end

    ~s(<article><a href="/">← All posts</a><h1>#{escape(title)}</h1>#{summary}#{body}</article>)
  end

  defp paragraph(text, class) when is_binary(text) and byte_size(text) > 0,
    do: ~s(<p class="#{class}">#{escape(text)}</p>)

  defp paragraph(_, _), do: ""

  defp notice(conn, blog, status, title),
    do:
      document(
        conn,
        blog,
        status,
        title,
        ~s(<h1>#{escape(title)}</h1><p><a href="/">Back to the blog</a></p>)
      )

  defp document(conn, blog, status, title, body) do
    conn
    |> put_status(status)
    |> put_resp_header("cache-control", "no-store")
    |> put_resp_header("x-content-type-options", "nosniff")
    |> put_resp_header(
      "content-security-policy",
      "default-src 'none'; style-src 'self'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'"
    )
    |> html("""
    <!doctype html>
    <html lang="en">
    <head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
    <title>#{escape(title)}</title><link rel="stylesheet" href="/blog.css"></head>
    <body><header><a href="/">#{escape(blog.title)}</a></header><main>#{body}</main></body>
    </html>
    """)
  end

  defp escape(value), do: value |> Phoenix.HTML.html_escape() |> Phoenix.HTML.safe_to_string()
end
