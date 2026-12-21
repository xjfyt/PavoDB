// Optional interoperability check. Invoke the script from the PavoDB root.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";

const dir = await mkdtemp(join(tmpdir(), "pavo-mcp-"));
const file = join(dir, "offline.pavo");
const client = new Client({ name: "pavodb-check", version: "0.1.0-preview.1" });
const windows = process.platform === "win32";
const binDir = resolve(process.env.PAVO_BIN_DIR || "target/debug");
const binary = name => join(binDir, windows ? `${name}.exe` : name);
try {
  execFileSync(binary("pavo"), [file], {
    input: await readFile("examples/knowledge.cypher"), timeout: 30000,
  });
  const before = await readFile(file);
  await client.connect(new StdioClientTransport({
    command: process.env.PYTHON || (windows ? "python" : "python3"),
    args: ["-I", resolve("tools/mcp/server.py"), "--runner",
      binary("pavo-runner"), "--database", file],
  }));
  const { tools } = await client.listTools();
  assert.deepEqual(tools.map(t => t.name).sort(), [
    "pavo_analyze", "pavo_catalog", "pavo_evidence", "pavo_ontology", "pavo_query",
  ]);
  const call = (name, args) => client.callTool({ name, arguments: args });
  const rows = async (name, args) => {
    const result = await call(name, args);
    assert.ok(!result.isError, JSON.stringify(result.content));
    assert.equal(result.structuredContent.truncated, false);
    return result.structuredContent.rows;
  };
  assert.equal((await rows("pavo_catalog", { view: "tables" })).length, 4);
  assert.equal((await rows("pavo_analyze", {
    procedure: "algo.pagerank", options: { topK: 2 },
  })).length, 2);
  const evidence = await rows("pavo_evidence", {
    options: { query: "树冠覆盖", seedLabels: ["Topic"], directed: false, hops: 1, topK: 1 },
  });
  assert.equal(evidence.length, 3);
  for (const citation of ["图 1", "第 6 页"]) assert.ok(JSON.stringify(evidence).includes(citation));
  const inferred = await rows("pavo_ontology", {
    procedure: "ontology.infer", options: { transitive: ["Cites"], explain: true },
  });
  assert.equal(inferred.length, 1);
  const grouped = await rows("pavo_query", {
    query: "CALL rag.global($options) RETURN *", params: { options: { query: "树冠覆盖" } },
  });
  assert.ok(grouped.length > 0);
  assert.equal((await call("pavo_query", { query: "MATCH (t:Topic) SET t.name='oops'" })).isError, true);
  assert.deepEqual(await readFile(file), before);
  console.log("SDK: discovery, five tools, two citations, write refusal and file integrity passed");
} finally {
  await client.close();
  await rm(dir, { recursive: true, force: true });
}
