import assert from 'node:assert/strict';
import test from 'node:test';
import config from '../lighthouserc.mjs';

const { collect, assert: asserted } = config.ci;

test('performance budgets use stable samples', () => {
  // "The median Lighthouse score of 5 runs is twice as stable as 1 run"
  // (https://github.com/GoogleChrome/lighthouse/blob/v13.6.0/docs/variability.md?plain=1#L94)
  assert.ok(collect.numberOfRuns >= 5);
});

// LHCI's defaults pass what should fail.
test('every assertion fails CI, has a bound and names how its runs aggregate', () => {
  for (const [audit, [level, options]] of Object.entries(asserted.assertions)) {
    // A `warn` exits 0.
    assert.equal(level, 'error', audit);
    // One without a bound it knows is graded as `minScore: 0.9`
    // (https://github.com/GoogleChrome/lighthouse-ci/blob/v0.16.1/packages/utils/src/assertions.js#L209).
    assert.ok('minScore' in options || 'maxNumericValue' in options, audit);
    // One without an aggregationMethod takes the run "most likely to pass"
    // (https://github.com/GoogleChrome/lighthouse-ci/blob/v0.16.1/packages/utils/src/assertions.js#L169,
    // https://github.com/GoogleChrome/lighthouse-ci/blob/v0.16.1/docs/configuration.md?plain=1#L767).
    assert.ok(['median', 'pessimistic'].includes(options.aggregationMethod), audit);
  }
});
