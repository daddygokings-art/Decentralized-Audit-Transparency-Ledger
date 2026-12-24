# ZAP 10049 (Storable and Cacheable Content)

The ZAP baseline reports (#1250, #1264, #1265, #1266 are duplicates of the same
alert) flag `/`, `/favicon.ico`, `/robots.txt` and `/sitemap.xml` on
`http://localhost:3000`.

## What is scanned

The `dast.yml` workflow does not start the Next.js app. Port 3000 is served by
`api/rest` (`src/server`, falling back to an inline Express stub in the
workflow). The root `next.config.js`, `next.config.mjs`, `next.config.ts` and
`middleware.ts` already send `Cache-Control: no-store, ...` for `/`,
`/robots.txt` and `/sitemap.xml`, so they are not the source of this alert.

## Cause

Those four routes deliberately answer with `Cache-Control: public, max-age=300`:

- the workflow stub (fixed to `no-store` in the commit for #1266), and
- `api/rest/src/cacheHeaders.ts` (`setPublicCacheHeaders`, used by
  `api/rest/src/dastTarget.ts` for `/`, `/favicon.ico`, `/robots.txt`,
  `/sitemap.xml`).

## Resolution

`setNoStoreHeaders` was added to `api/rest/src/cacheHeaders.ts` and
`dastTarget.ts` now uses it for the four scanned routes (commit 53df8e5).
`setPublicCacheHeaders` is unchanged because `server.ts` still uses it. Hashed
assets under `/_next/static` may stay cacheable; ZAP does not scan them in the
baseline.
