# Stowpot blog starter

This Node.js starter reads published posts from Stowpot through the TypeScript SDK. A read-scoped credential is sufficient and stays in the server environment. Posts move between the matching `Blog Draft` and `Blog Post` content types when you publish or unpublish. The site only reads the configured `Blog Post` type. Published posts are available at stable item URLs and updates appear on refresh.

Set these variables on your Node host.

| Name | Value |
|---|---|
| `STOWPOT_URL` | HTTPS CMS origin, or an HTTP loopback origin for local development |
| `STOWPOT_TOKEN` | Read-scoped Stowpot token |
| `STOWPOT_BLOG_TYPE_ID` | ID of the `Blog Post` content type |
| `BLOG_TITLE` | Optional blog title |
| `BLOG_DESCRIPTION` | Optional one-line description |
| `PORT` | Optional port, default 3000 |

The starter uses the host's normal Node install and start commands, `npm install` and `npm start`. Before the SDK's registry release, use the local preview archive, which includes the npm package tarball.
