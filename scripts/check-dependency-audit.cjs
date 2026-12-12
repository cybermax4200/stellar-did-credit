const { spawnSync } = require("node:child_process");

// Consolidated ignore list for the dependency-audit gate.
// Each entry documents the advisory, why it is ignored, and a tracking reference.
// Remove entries once the upstream dependency ships a patched release and the
// lockfile is updated.
// - GHSA-vfj7-8cjw-p6xm (braces): no patched release available; transitive via
//   dev tooling. Tracking: https://github.com/advisories/GHSA-vfj7-8cjw-p6xm
// - CVE-2026-93687: no patched release available at time of ignore; transitive
//   dependency. Tracking: https://nvd.nist.gov/vuln/detail/CVE-2026-93687
const ignoredAdvisories = new Set(["GHSA-vfj7-8cjw-p6xm"]);
const ignoredCves = new Set(["CVE-2026-93687"]);

const audit = spawnSync("pnpm", ["audit", "--audit-level=high", "--json"], {
  encoding: "utf8",
  shell: false,
});

if (audit.error) {
  console.error("Could not run pnpm audit:", audit.error.message);
  process.exit(1);
}

let report;
try {
  report = JSON.parse(audit.stdout);
} catch {
  console.error("pnpm audit did not return a valid JSON report.");
  if (audit.stderr) console.error(audit.stderr.trim());
  if (audit.stdout) console.error(audit.stdout.trim());
  process.exit(1);
}

const advisories = Object.values(report.advisories ?? {});
if (audit.status !== 0 && advisories.length === 0) {
  console.error("pnpm audit failed without returning advisory details.");
  if (audit.stderr) console.error(audit.stderr.trim());
  process.exit(1);
}

const isIgnored = ({ github_advisory_id, cves = [] }) =>
  ignoredAdvisories.has(github_advisory_id) ||
  cves.some((cve) => ignoredCves.has(cve));

const blockingAdvisories = advisories.filter(
  ({ severity, github_advisory_id, cves }) =>
    ["high", "critical"].includes(severity) &&
    !isIgnored({ github_advisory_id, cves }),
);

if (blockingAdvisories.length > 0) {
  for (const advisory of blockingAdvisories) {
    console.error(
      `${advisory.severity}: ${advisory.module_name} ${advisory.github_advisory_id}`,
    );
  }
  process.exit(1);
}

const ignoredHits = advisories.filter(({ github_advisory_id, cves }) =>
  isIgnored({ github_advisory_id, cves }),
);
if (ignoredHits.length > 0) {
  const labels = ignoredHits.map(
    ({ github_advisory_id, cves }) =>
      github_advisory_id ||
      (Array.isArray(cves) && cves.length > 0 ? cves.join(", ") : "unknown"),
  );
  console.log(`Ignored known advisories: ${[...new Set(labels)].join(", ")}`);
}
