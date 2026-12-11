import { createServer } from "node:http";
import { readFile } from "node:fs/promises";
import { Stowpot, StowpotError } from "@stowpot/client";

const uuid = /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i;
const blogType = process.env.STOWPOT_BLOG_TYPE_ID?.toLowerCase();
if (!blogType || !uuid.test(blogType)) {
  throw new Error("Set STOWPOT_BLOG_TYPE_ID to the installed Blog Post type ID");
}
const cms = new Stowpot({
  baseUrl: process.env.STOWPOT_URL,
  token: process.env.STOWPOT_TOKEN
});
const title = process.env.BLOG_TITLE || "My Stowpot blog";
const description = process.env.BLOG_DESCRIPTION || "Writing and notes";
const css = await readFile(new URL("site.css", import.meta.url));

const entities = { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" };
const escape = (text) => String(text).replace(/[&<>"']/g, (character) => entities[character]);

function page(heading, body) {
  return `<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<title>${escape(heading)}</title><link rel="stylesheet" href="/site.css"></head>
<body><header><a href="/">${escape(title)}</a></header><main>${body}</main></body></html>`;
}

function html(response, status, heading, body) {
  response.writeHead(status, {
    "Content-Type": "text/html; charset=utf-8",
    "Cache-Control": "no-store",
    "Content-Security-Policy": "default-src 'none'; style-src 'self'; base-uri 'none'; frame-ancestors 'none'",
    "X-Content-Type-Options": "nosniff"
  }).end(page(heading, body));
}

function missing(response) {
  html(response, 404, "Post not found", "<h1>Post not found</h1><p><a href='/'>Back to the blog</a></p>");
}

async function index(response, url) {
  const cursor = url.searchParams.get("cursor");
  if (cursor && !uuid.test(cursor)) {
    return html(response, 400, "Invalid page", "<h1>Invalid page</h1><p><a href='/'>Back to the blog</a></p>");
  }
  const posts = await cms.listItems({ contentTypeId: blogType, cursor, limit: 12 });
  const formatDate = new Intl.DateTimeFormat("en", { dateStyle: "long", timeZone: "UTC" });
  const listing = posts.items.map((item) => `<li>
    <time datetime="${escape(item.created_at)}">${formatDate.format(new Date(item.created_at))}</time>
    <h2><a href="/posts/${encodeURIComponent(item.id)}">${escape(item.title)}</a></h2>
  </li>`).join("");
  const next = posts.next_cursor ? `<a class="older" href="/?cursor=${encodeURIComponent(posts.next_cursor)}">Older posts <span aria-hidden="true">→</span></a>` : "";
  html(response, 200, title, `<section class="intro"><h1>${escape(title)}</h1><p>${escape(description)}</p></section>
    ${listing ? `<ol>${listing}</ol>` : "<p>No published posts yet.</p>"}${next}`);
}

async function post(response, id) {
  const item = await cms.getItem(id);
  if (item.archived_at || item.content_type?.id !== blogType || item.content.format !== "json") {
    return missing(response);
  }
  const { body, summary } = item.content.value ?? {};
  const paragraphs = typeof body === "string" ? body.split(/\r?\n\s*\r?\n/).map((text) => `<p>${escape(text).replaceAll("\n", "<br>")}</p>`).join("") : "";
  const lead = typeof summary === "string" && summary.trim() ? `<p class="lead">${escape(summary)}</p>` : "";
  html(response, 200, item.title, `<article><a class="back" href="/">← All posts</a><h1>${escape(item.title)}</h1>${lead}${paragraphs}</article>`);
}

const port = Number(process.env.PORT ?? 3000);
createServer(async (request, response) => {
  if (request.method !== "GET") return response.writeHead(405, { Allow: "GET" }).end();
  try {
    const url = new URL(request.url, "http://localhost");
    if (url.pathname === "/site.css") {
      return response.writeHead(200, { "Content-Type": "text/css; charset=utf-8" }).end(css);
    }
    if (url.pathname === "/") return await index(response, url);
    const id = url.pathname.startsWith("/posts/") ? url.pathname.slice("/posts/".length) : "";
    if (uuid.test(id)) return await post(response, id);
    return missing(response);
  } catch (error) {
    if (error instanceof StowpotError && error.status === 404) return missing(response);
    html(response, 503, "Blog unavailable", "<h1>Blog unavailable</h1><p>Check that Stowpot is reachable and the blog credential can read items.</p>");
  }
}).listen(port, () => process.stdout.write(`Blog listening on port ${port}\n`));
