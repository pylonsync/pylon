#!/usr/bin/env node
// Refresh the bundled list of throwaway email domains.
//
//   node tools/update-disposable-domains.mjs
//
// Source: https://github.com/disposable-email-domains/disposable-email-domains
// (CC0). release.sh runs this for every release. The new list is refused,
// and the old one kept, when it is much shorter, holds something that is not
// a domain, or names a large mail provider.

import { readFileSync, renameSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

const SOURCE =
	"https://raw.githubusercontent.com/disposable-email-domains/disposable-email-domains/main/disposable_email_blocklist.conf";
const TARGET = fileURLToPath(new URL("../crates/auth/src/disposable_domains.txt", import.meta.url));

const DOMAIN = /^(?=.{4,253}$)([a-z0-9_]([a-z0-9_-]{0,61}[a-z0-9])?\.)+([a-z]{2,63}|xn--[a-z0-9-]{1,59})$/;
const MAIL_PROVIDERS = [
	"aol.com", "duck.com", "fastmail.com", "gmail.com", "gmx.com", "gmx.de", "googlemail.com", "hey.com",
	"hotmail.com", "icloud.com", "live.com", "mac.com", "mail.com", "mail.ru", "me.com", "msn.com",
	"outlook.com", "pm.me", "privaterelay.appleid.com", "proton.me", "protonmail.com", "qq.com", "163.com",
	"tuta.com", "tutanota.com", "yahoo.com", "yandex.ru", "ymail.com", "zoho.com",
];

function fail(reason) {
	console.error(`disposable domains: ${reason}. The list is unchanged.`);
	process.exit(1);
}

const response = await fetch(SOURCE, { signal: AbortSignal.timeout(30_000) }).catch((e) => fail(e.message));
if (!response.ok) fail(`the source answered ${response.status}`);

const domains = [...new Set((await response.text()).split("\n").map((line) => line.trim().toLowerCase()))]
	.filter((line) => line && !line.startsWith("#") && !line.startsWith("//"))
	.sort();

let current = [];
try {
	current = readFileSync(TARGET, "utf8").split("\n").filter(Boolean);
} catch (e) {
	if (e.code !== "ENOENT") throw e;
}

if (domains.length < Math.max(5_000, current.length * 0.8)) fail(`the new list has only ${domains.length} domains`);
const invalid = domains.find((domain) => !DOMAIN.test(domain));
if (invalid) fail(`"${invalid}" is not a domain`);
const provider = MAIL_PROVIDERS.find((domain) => domains.includes(domain));
if (provider) fail(`it holds ${provider}`);

writeFileSync(`${TARGET}.new`, `${domains.join("\n")}\n`);
renameSync(`${TARGET}.new`, TARGET);
console.log(`disposable domains: ${domains.length} (was ${current.length})`);
