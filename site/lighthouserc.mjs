import { readingRoutes } from './config/blog.mjs';

// `?theme=day`: without it local time picks the palette, and half of CI's runs would audit each.
const QUERY = '?theme=day';
const MEDIAN = { aggregationMethod: 'median' };
// What must never regress is held to its worst run: a median passes a check that failed one run.
const EVERY_RUN = { aggregationMethod: 'pessimistic' };
const REVEAL_BUDGET_MS = 6500;

export default {
  ci: {
    collect: {
      staticDistDir: './dist',
      numberOfRuns: 5,
      // A run otherwise ends once the page looks loaded, even under the boot splash, and then
      // audits the splash and finds no mark (https://github.com/GoogleChrome/lighthouse/issues/3748).
      settings: { pauseAfterLoadMs: REVEAL_BUDGET_MS },
      url: ['', ...readingRoutes()].map((route) => `http://localhost/${route}${QUERY}`),
    },
    assert: {
      assertions: {
        'categories:accessibility': ['error', { minScore: 0.9, ...MEDIAN }],
        // Its own assertion: it weighs little in the category
        // (https://github.com/GoogleChrome/lighthouse/blob/v13.6.0/core/config/default-config.js#L532), whose
        // budget a total contrast failure still clears.
        'color-contrast': ['error', { minScore: 1, ...EVERY_RUN }],
        // Its own assertion: the category weighs it 0
        // (https://github.com/GoogleChrome/lighthouse/blob/v13.6.0/core/config/default-config.js#L585).
        'label-content-name-mismatch': ['error', { minScore: 1, ...EVERY_RUN }],
        'categories:seo': ['error', { minScore: 0.9, ...MEDIAN }],
        'categories:best-practices': ['error', { minScore: 0.9, ...MEDIAN }],
        'categories:performance': ['error', { minScore: 0.7, ...MEDIAN }],
        'first-contentful-paint': ['error', { maxNumericValue: 3000, ...MEDIAN }],
        // LCP, speed-index and interactive are CI's median plus its run spread.
        'largest-contentful-paint': ['error', { maxNumericValue: 3100, ...MEDIAN }],
        'speed-index': ['error', { maxNumericValue: 4300, ...MEDIAN }],
        interactive: ['error', { maxNumericValue: 3100, ...MEDIAN }],
        'total-blocking-time': ['error', { maxNumericValue: 200, ...MEDIAN }],
        'cumulative-layout-shift': ['error', { maxNumericValue: 0.1, ...MEDIAN }],
        'user-timings:pixtuoid-revealed': [
          'error',
          { maxNumericValue: REVEAL_BUDGET_MS, ...EVERY_RUN },
        ],
      },
    },
  },
};
