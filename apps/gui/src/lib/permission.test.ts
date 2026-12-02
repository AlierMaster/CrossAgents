import assert from "node:assert/strict";
import { test } from "node:test";
import { PERMISSION_OPTIONS, bypassOnlyReasonOf, configWithPermission, isPermissionUnusable, permissionOf } from "./permission.ts";

test("permissionOf reads the three stored states and treats anything else as follow-the-run", () => {
  assert.equal(permissionOf({ config: { permission: "guard" } }), "guard");
  assert.equal(permissionOf({ config: { permission: "bypass" } }), "bypass");
  assert.equal(permissionOf({ config: { permission: "deny" } }), "deny");
  assert.equal(permissionOf({ config: {} }), null);
  assert.equal(permissionOf({ config: { permission: "whatever" } }), null);
  assert.equal(permissionOf({ config: null }), null);
  assert.equal(permissionOf({}), null);
});

test("the form offers four choices, each with its line, starting at follow-the-run", () => {
  assert.deepEqual(
    PERMISSION_OPTIONS.map((o) => o.value),
    [null, "guard", "bypass", "deny"],
  );
  for (const option of PERMISSION_OPTIONS) assert.ok(option.label && option.hint && option.short);
});

test("configWithPermission writes the choice into a createAgent body and 跟随 removes it", () => {
  assert.deepEqual(configWithPermission({ account: "a" }, "bypass"), { account: "a", permission: "bypass" });
  assert.deepEqual(configWithPermission({ account: "a", permission: "deny" }, "guard"), { account: "a", permission: "guard" });
  // 跟随 stores nothing, so a template's own permission is not handed to the new agent.
  assert.deepEqual(configWithPermission({ account: "a", permission: "deny" }, null), { account: "a" });
  assert.deepEqual(configWithPermission(null, "bypass"), { permission: "bypass" });
  assert.deepEqual(configWithPermission({}, null), {});
});

test("bypassOnlyReasonOf and isPermissionUnusable read plugin metadata without hardcoding vendor names", () => {
  const reason = "This CLI cannot ask before each action on Windows; set permission to bypass";
  assert.equal(bypassOnlyReasonOf({ bypass_only_reason: reason }), reason);
  assert.equal(bypassOnlyReasonOf({ bypass_only_reason: "   " }), undefined);
  assert.equal(bypassOnlyReasonOf({}), undefined);
  assert.equal(bypassOnlyReasonOf(undefined), undefined);
  assert.equal(isPermissionUnusable("Cannot use this permission on Windows", reason), true);
  assert.equal(isPermissionUnusable("请改成自动执行模式", reason), true);
  assert.equal(isPermissionUnusable("CLI binary not found", reason), false);
  assert.equal(isPermissionUnusable("Cannot use this permission on Windows", undefined), false);
});
