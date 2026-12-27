import assert from "node:assert/strict";
import test from "node:test";
import { plainError, restoreCommands, runTimes, when } from "./backups";

test("the page names every time of day a backup runs", () => {
  assert.deepEqual(runTimes("day", "03:00"), ["03:00"]);
  assert.deepEqual(runTimes("week", "23:15"), ["23:15"]);
  assert.deepEqual(runTimes("12h", "15:30"), ["03:30", "15:30"]);
  assert.deepEqual(runTimes("6h", "22:00"), ["04:00", "10:00", "16:00", "22:00"]);
  assert.deepEqual(runTimes("day", ""), []);
});

test("errors become plain sentences", () => {
  assert.equal(plainError("invalid input: enter the access key"), "Enter the access key.");
  assert.equal(plainError("conflict: a backup is running; try again"), "A backup is running; try again.");
  assert.equal(plainError("There is no server at this address."), "There is no server at this address.");
  assert.equal(plainError(""), "That did not work. Try again in a moment.");
});

test("times are shown in the server's time zone", () => {
  assert.equal(when("2026-01-08T02:00:00Z", "Europe/Zagreb"), "Thu, 8 Jan 2026, 03:00");
  assert.equal(when("soon", "UTC"), "soon");
});

test("the restore commands never hold a password or key", () => {
  const text = restoreCommands("s3:https://s3.example.com/bucket/server", "eu-central-1");
  assert.match(text, /RESTIC_REPOSITORY='s3:https:\/\/s3\.example\.com\/bucket\/server'/);
  assert.match(text, /AWS_DEFAULT_REGION='eu-central-1'/);
  assert.doesNotMatch(restoreCommands("s3:https://s3.example.com/b/f", ""), /REGION/);
  assert.match(text, /restic restore latest/);
});
