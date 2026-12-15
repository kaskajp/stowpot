# Stowpot TypeScript SDK

[Stowpot CMS](https://stowpot.com/) · [SDK guide](https://stowpot.com/docs/sdks#typescript) · [REST API reference](https://stowpot.com/docs/rest-api)

The npm package compiles TypeScript source for Node.js 20 and later, with declarations from the same build. Keep scoped credentials on the server.

Install the package from npm.

```sh
npm install @stowpot/client
```

```ts
import { Stowpot } from "@stowpot/client";

const { STOWPOT_URL, STOWPOT_TOKEN } = process.env;
if (!STOWPOT_URL || !STOWPOT_TOKEN) throw new Error("Missing Stowpot configuration");

const cms = new Stowpot({ baseUrl: STOWPOT_URL, token: STOWPOT_TOKEN });
const page = await cms.listItems({ q: "garage", limit: 20 });
console.log(page.items.map(({ title }) => title));
```

Pass `next_cursor` as `cursor` on your next list call. API failures expose `status`, `code`, and `field` through `StowpotError`. The client accepts HTTPS and HTTP on loopback and blocks redirects.

For local development, run `npm ci` and `npm pack` here, then install the resulting tarball into your project with `npm install /path/to/stowpot-client-0.1.1.tgz`.
