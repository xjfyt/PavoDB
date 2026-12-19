import { fileURLToPath } from "node:url";
import { Session } from "./pavodb.ts";

const runner = process.env.PAVO_RUNNER ?? fileURLToPath(
  new URL("../../target/debug/pavo-runner", import.meta.url),
);
const db = await Session.open({ runner });
try {
  await db.write(async tx => {
    await tx.query("CREATE NODE TABLE Paper(id INT64 PRIMARY KEY, title STRING, source STRING)");
    await tx.query("CREATE NODE TABLE Topic(id INT64 PRIMARY KEY, name STRING)");
    await tx.query("CREATE REL TABLE Mentions(FROM Paper TO Topic, evidence STRING)");
    await tx.query("CREATE (:Topic {id:1, name:$name})", { name: "树冠覆盖" });
    await tx.query(
      "UNWIND $papers AS p MATCH (t:Topic {id:1}) " +
      "CREATE (:Paper {id:p.id, title:p.title, source:p.source})-[:Mentions {evidence:p.cite}]->(t)",
      { papers: [
        { id: 9223372036854775807n, title: "树冠覆盖率", source: "trees.md", cite: "图 1" },
        { id: 2, title: "公园实测", source: "parks.md", cite: "第 6 页" },
      ] },
    );
  });
  const result = await db.call("rag.context", {
    query: "树冠覆盖率", seedLabels: ["Topic"], edgeLabels: ["Mentions"],
    topK: 1, directed: false, hops: 1,
  });
  for (const row of result.rows) {
    console.dir(Object.fromEntries(result.columns.map((c, i) => [c, row[i]])), { depth: null });
  }
} finally {
  await db.close();
}
