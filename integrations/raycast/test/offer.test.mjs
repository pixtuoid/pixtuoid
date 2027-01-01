import assert from "node:assert/strict";
import { test } from "node:test";
import { offeredChange } from "../src/offer.ts";

test("a connected source offers its disconnect, its CLI present or not", () => {
  assert.equal(offeredChange({ connected: true, cli_present: true }), "disconnect");
  assert.equal(offeredChange({ connected: true, cli_present: false }), "disconnect");
});

test("a connect is offered only for a CLI pixtuoid detects", () => {
  assert.equal(offeredChange({ connected: false, cli_present: true }), "connect");
  assert.equal(offeredChange({ connected: false, cli_present: false }), undefined);
});
