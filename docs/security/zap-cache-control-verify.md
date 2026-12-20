# Verifying ZAP 10049 locally

Start the DAST target on port 3000 (see `.github/workflows/dast.yml`), then:

```sh
for p in / /favicon.ico /robots.txt /sitemap.xml; do
  echo "== $p"; curl -sI "http://localhost:3000$p" | grep -iE '^(cache-control|pragma|expires):'
done
```

Expected for every path: `Cache-Control` containing `no-store`, `Pragma: no-cache`
and `Expires: 0`. A `public, max-age=...` value means 10049 will fire again.
Not executed as part of this change; see docs/security/zap-cache-control.md.
