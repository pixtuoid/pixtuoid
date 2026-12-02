// Injected at build time: the latest release TAG, or the workspace Cargo.toml
// version as the tag-less fallback (config/released-version.mjs via astro.config.mjs).
declare const __PIXTUOID_VERSION__: string;
// The workspace Cargo.toml's `description`, the tagline.
declare const __PIXTUOID_TAGLINE__: string;
// Build-time GitHub star count, or null when the API was unreachable at build
// (offline builds must not fail) — consumers omit the count then.
declare const __GH_STARS__: string | null;

// The cross-component runtime globals (README.md "Cross-component seams") that
// TypeScript reads; optional, since reduced-motion and pre-boot states leave some unset.
interface Window {
  /** THE site clock boundary (7/19) — defined in Base.astro's head boot. */
  __pixNight?: () => boolean;
  /** Per-frame dimmer opacity — written by OfficeBackdrop's controller. */
  __pixLights?: number;
  /** Hire a coworker into the live office — set once the wasm office boots.
   * Resolves to whether the engine admitted the hire (`Office::hire`'s contract). */
  __pixHire?: () => Promise<boolean>;
  /** Boot splash lifted (mirrors the one-shot pix:revealed for a late listener);
   * set by Base.astro. Gates OfficeBackdrop's office-reveal roll. */
  __pixRevealed?: boolean;
  /** Office boot RESOLVED (live / failed / unsupported) — set by OfficeBackdrop. */
  __pixEngineReady?: boolean;
  /** office-driver.js's officeHost memo. */
  __pixOfficeHost?: Promise<unknown> | null;
}
