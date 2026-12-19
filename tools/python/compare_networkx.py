"""Optional differential check against NetworkX on deterministic small graphs."""
import argparse
from collections import defaultdict
from math import isclose
from random import Random

import networkx as nx

from pavodb import Session


def compare(db, seed):
    rng = Random(seed)
    count = 4 + seed % 7
    edges = [{"src": u, "dst": v, "cost": rng.randint(1, 20)}
             for u in range(count - 1) for v in range(count - 1)
             if u != v and rng.random() < 0.35]
    with db.transaction(read_only=False):
        db.query("CREATE NODE TABLE V(id INT64 PRIMARY KEY)")
        db.query("CREATE REL TABLE E(FROM V TO V, cost INT64)")
        db.query("UNWIND $ids AS i CREATE (:V {id:i})", {"ids": list(range(count))})
        if edges:
            db.query("UNWIND $edges AS e MATCH (a:V {id:e.src}), (b:V {id:e.dst}) "
                     "CREATE (a)-[:E {cost:e.cost}]->(b)", {"edges": edges})
    ids = dict(db.query("MATCH (v:V) RETURN v.id, id(v)").rows)
    graph = nx.DiGraph()
    graph.add_nodes_from(ids.values())
    multi = nx.MultiGraph()
    multi.add_nodes_from(ids.values())
    for edge in edges:
        for g in (graph, multi):
            g.add_edge(ids[edge["src"]], ids[edge["dst"]], cost=edge["cost"])
    simple = nx.Graph(graph)

    def verify(name, column, expected, **options):
        rows = list(db.call("algo." + name, options).records())
        got = {r["nodeId"]: r[column] for r in rows}
        if (len(rows) != len(expected) or got.keys() != expected.keys()
                or any(not isclose(got[i], expected[i], abs_tol=1e-10) for i in expected)):
            raise AssertionError((seed, name, options, got, expected))

    for name, groups in [("wcc", nx.weakly_connected_components(graph)),
                         ("scc", nx.strongly_connected_components(graph))]:
        verify(name, "componentId", {i: min(group) for group in groups for i in group})
    for source in graph:
        verify("bfs", "depth", nx.single_source_shortest_path_length(graph, source), source=source)
        verify("dijkstra", "cost", nx.single_source_dijkstra_path_length(
            graph, source, weight="cost"), source=source, weight="cost")
    verify("degree", "score", dict(graph.degree()))
    verify("betweenness", "score", nx.betweenness_centrality(graph))
    verify("closeness", "score", nx.closeness_centrality(graph.reverse()))
    verify("harmonic", "score", nx.harmonic_centrality(graph.reverse()), normalized=False)
    verify("triangles", "triangles", nx.triangles(simple))
    verify("clustering", "coefficient", nx.clustering(simple))
    verify("kcore", "core", nx.core_number(simple))

    forest = list(db.call("algo.mst", {"weight": "cost", "directed": False}).records())
    if ({r["nodeId"] for r in forest} != set(graph) or len(forest) != count
            or sum(r["weight"] for r in forest) != nx.minimum_spanning_tree(
                multi, weight="cost").size(weight="cost")):
        raise AssertionError((seed, "mst", forest))

    partition = defaultdict(set)
    rows = list(db.call("algo.louvain", {"weight": "cost"}).records())
    for row in rows:
        partition[row["communityId"]].add(row["nodeId"])
    score = nx.community.modularity(multi, partition.values(), weight="cost") if edges else 0
    if (len(rows) != count or {r["nodeId"] for r in rows} != set(graph)
            or any(not isclose(r["modularity"], score, abs_tol=1e-10) for r in rows)):
        raise AssertionError((seed, "louvain", score, rows))


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--runner", required=True)
    args = cli.parse_args()
    for case in range(24):
        with Session(runner=args.runner) as session:
            compare(session, case)
    print(f"NetworkX {nx.__version__}: 24 graphs, 13 procedures passed")
