import type { Response } from "express";

export function setPublicCacheHeaders(res: Response): void {
  res.setHeader("Cache-Control", "public, max-age=300");
  res.removeHeader("Pragma");
  res.removeHeader("Expires");
}

/** ZAP 10049: mark a response as not storable/cacheable. */
export function setNoStoreHeaders(res: Response): void {
  res.setHeader("Cache-Control", "no-store, no-cache, must-revalidate, proxy-revalidate, max-age=0");
  res.setHeader("Pragma", "no-cache");
  res.setHeader("Expires", "0");
}
