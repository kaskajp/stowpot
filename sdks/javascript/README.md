# Stowpot JavaScript SDK

Use this package from a Node.js server with Node 20 or later. Keep the token on the server and choose a scope that matches the operation.

```js
import { Stowpot } from "@stowpot/client";

const cms = new Stowpot({
  baseUrl: process.env.STOWPOT_URL,
  token: process.env.STOWPOT_TOKEN
});
const page = await cms.listItems({ q: "garage", limit: 20 });
console.log(page.items.map(({ title }) => title));
```

The initial SDK supports item and content type operations, pagination, item revisions, archive and restore, and idempotent item creation. Pass `next_cursor` as `cursor` on your next list call. API failures expose `status`, `code`, and `field` through `StowpotError`. Network failures propagate separately. The client accepts HTTPS and HTTP on loopback and blocks redirects.

Install from this directory with `npm install /path/to/sdks/javascript`. The package includes TypeScript declarations.
