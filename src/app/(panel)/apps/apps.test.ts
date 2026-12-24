import assert from "node:assert/strict";
import test from "node:test";
import { APP_NAME_PATTERN, isAppName, isPanelAppFolder } from "./appName";
import { envText, readEnvText, sameEnvText } from "./envText";
import { withoutLogin } from "./repoUrl";

test("variables are read one per line, blank lines and notes left out", () => {
  assert.deepEqual(readEnvText("A=1\r\n\n# note\nB = x=y \nEMPTY=", "Variables"), {
    ok: true,
    env: [
      { key: "A", value: "1" },
      { key: "B", value: " x=y" },
      { key: "EMPTY", value: "" },
    ],
  });
});

test("a line that is not NAME=value is refused by its number, without repeating it", () => {
  for (const [text, lines] of [
    ["A=1\nexport TOKEN=abc", "line 2 is"],
    ["MY-KEY=abc", "line 1 is"],
    ["KEY=first\nAbCdEfGh1234\nxyz==", "line 2 is"],
    ["1A=abc\n2B=abc", "line 1, 2 are"],
    ["-\n-\n-\n-\n-\n-", "line 1, 2, 3, 4, 5 and more are"],
  ]) {
    const read = readEnvText(text, "Variables");
    assert.equal(read.ok, false);
    if (!read.ok) {
      assert.ok(read.error.startsWith(`Variables: ${lines} not NAME=value`), read.error);
      assert.ok(!read.error.includes("abc"));
    }
  }
});

test("two texts are the same when they hold the same variables", () => {
  assert.ok(sameEnvText("A=1\r\nB=2", "# note\nA=1\n\nB=2\n"));
  assert.ok(!sameEnvText("A=1", "A=1\nB=2"));
  assert.ok(!sameEnvText("A=1", "A=2"));
  assert.ok(!sameEnvText("broken line", "other line"));
  assert.ok(sameEnvText("my.name=1\r\nB=2", "my.name=1\nB=2"));
  assert.equal(envText([{ key: "A", value: "1" }, { key: "B", value: "x=y" }]), "A=1\nB=x=y");
});

test("app names have 2 to 32 characters in the form and on the server", () => {
  const form = new RegExp(`^(?:${APP_NAME_PATTERN})$`, "v");
  for (const name of ["hr", "my-app", "a".repeat(32)]) {
    assert.ok(isAppName(name) && form.test(name), name);
  }
  for (const name of ["a", "-a", "a-", "My", "a_b", "a".repeat(33)]) {
    assert.ok(!isAppName(name) && !form.test(name), name);
  }
});

test("only folders inside /srv/apps are offered for deletion", () => {
  assert.ok(isPanelAppFolder("/srv/apps/shop"));
  assert.ok(isPanelAppFolder("/srv/apps/shop/"));
  for (const dir of ["", "/srv/apps", "/srv/apps/", "/srv/apps/../x", "/var/www/shop", "/srv/apps-old/shop"]) {
    assert.ok(!isPanelAppFolder(dir), dir);
  }
});

test("a repository address is written down without its login", () => {
  assert.equal(withoutLogin("https://me:key@git.example.com/a/b.git"), "https://git.example.com/a/b.git");
  assert.equal(withoutLogin("https://me:k@y@git.example.com/a@b.git"), "https://git.example.com/a@b.git");
  assert.equal(withoutLogin("https://github.com/a/b.git"), "https://github.com/a/b.git");
  assert.equal(withoutLogin("git@github.com:a/b.git"), "git@github.com:a/b.git");
});
