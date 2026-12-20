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

## Note to maintainers

`api/rest/src/cacheHeaders.ts` was intentionally not changed here (outside this
change's scope). To clear 10049 on the real target, make `setPublicCacheHeaders`
send `no-store, no-cache, must-revalidate` (and keep `Pragma`/`Expires`), or stop
calling it for these four paths. Hashed assets under `/_next/static` may stay
cacheable; ZAP does not scan them in the baseline.
