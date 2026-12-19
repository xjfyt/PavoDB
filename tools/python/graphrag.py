"""Synthetic document -> topic -> supporting evidence, entirely on a memory graph."""
import argparse
import json

from pavodb import Session


def ingest(db, documents, topics, mentions):
    """Load one fresh graph atomically, refusing to silently drop missing endpoints."""
    with db.transaction(read_only=False):
        db.query("CREATE NODE TABLE Doc(id INT64, title STRING, source STRING, PRIMARY KEY(id))")
        db.query("CREATE NODE TABLE Topic(id INT64, name STRING, PRIMARY KEY(id))")
        db.query("CREATE REL TABLE Mentions(FROM Doc TO Topic, evidence STRING)")
        db.query("UNWIND $docs AS d CREATE (:Doc {id:d.id, title:d.title, source:d.source})",
                 {"docs": documents})
        db.query("UNWIND $topics AS t CREATE (:Topic {id:t.id, name:t.name})",
                 {"topics": topics})
        result = db.query(
            "UNWIND $mentions AS link MATCH (d:Doc {id:link.doc}), (t:Topic {id:link.topic}) "
            "CREATE (d)-[r:Mentions {evidence:link.evidence}]->(t) RETURN count(r) AS inserted",
            {"mentions": mentions})
        if result.rows != [[len(mentions)]]:
            raise ValueError("missing or ambiguous mention endpoints")


def demo(db, query):
    ingest(db,
           [{"id": 11, "title": "城市树木调查", "source": "trees.md"},
            {"id": 12, "title": "社区公园观察", "source": "parks.md"}],
           [{"id": 21, "name": "树冠覆盖"}],
           [{"doc": 11, "topic": 21, "evidence": "图 1"},
            {"doc": 12, "topic": 21, "evidence": "第 6 页"}])
    return db.call("rag.context", {"query": query, "seedLabels": ["Topic"],
                                   "topK": 1, "directed": False, "hops": 1})


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--runner", help="trusted pavo-runner executable, defaults to PAVO_RUNNER")
    cli.add_argument("--query", default="树冠覆盖")
    args = cli.parse_args()
    with Session(runner=args.runner) as session:
        for record in demo(session, args.query).records():
            print(json.dumps(record, ensure_ascii=False, allow_nan=False))
