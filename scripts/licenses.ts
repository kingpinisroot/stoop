// Prints the licenses of all crates that end up in stoopd and stoop-ui. The .deb ships this list, because the
// programs contain that code. Usage: node scripts/licenses.ts
import { execFileSync } from "node:child_process";
import { readdirSync, readFileSync, statSync } from "node:fs";
import { dirname, join } from "node:path";

type Package = { id: string; name: string; version: string; license: string | null; repository: string | null; manifest_path: string };
type Metadata = {
  packages: Package[];
  workspace_members: string[];
  resolve: { nodes: { id: string; deps: { pkg: string; dep_kinds: { kind: string | null }[] }[] }[] };
};

const text = execFileSync("cargo", ["metadata", "--format-version", "1", "--locked", "--features", "vulkan", "--filter-platform", "x86_64-unknown-linux-gnu"], { encoding: "utf8", maxBuffer: 1 << 28 });
const { packages, workspace_members, resolve } = JSON.parse(text) as Metadata;
const nodes = new Map(resolve.nodes.map((node) => [node.id, node]));

/** Everything that is linked, so neither test nor build dependencies. */
const linked = new Set<string>(), open = [...workspace_members];
for (let id = open.pop(); id; id = open.pop()) {
  if (linked.has(id)) continue;
  linked.add(id);
  open.push(...nodes.get(id)!.deps.filter(({ dep_kinds }) => dep_kinds.some(({ kind }) => kind === null)).map(({ pkg }) => pkg));
}

const used = packages.filter(({ id }) => linked.has(id) && !workspace_members.includes(id)).sort((a, b) => a.name.localeCompare(b.name, "en"));
/** Many crates share the same text, so each one appears only once. */
const texts = new Map<string, string[]>();
for (const { name, version, license, repository, manifest_path } of used) {
  console.log(`${name} ${version}: ${license ?? "see its license file"}${repository ? `, ${repository}` : ""}`);
  for (const path of files(dirname(manifest_path))) {
    const content = readFileSync(path, "utf8").trim();
    texts.set(content, [...(texts.get(content) ?? []), `${name} ${version}`]);
  }
}
for (const [content, names] of texts) console.log(`\n${"=".repeat(80)}\n${[...new Set(names)].join(", ")}\n${"=".repeat(80)}\n${content}`);

/** License files of a crate, and of the C and C++ code that some of them bring along. */
function files(folder: string): string[] {
  return readdirSync(folder, { recursive: true, encoding: "utf8" })
    .filter((path) => /(^|\/)(licen[cs]e|copying|notice|copyright)[^/]*$/i.test(path) && !/\.(rs|py|js|json|toml|h|c|cpp)$/i.test(path))
    .map((path) => join(folder, path)).filter((path) => statSync(path).isFile()).sort();
}
