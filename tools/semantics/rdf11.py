"""Check W3C RDF 1.1 syntax, expected graph and independent parser separately."""
from collections import Counter
import logging
from pathlib import Path
from urllib.parse import urljoin, urlparse
import urllib.request

from rdflib.compare import isomorphic
from support import arguments, call, rdf, save

REV = "ab6f47a1c81b1259d579233ec8be4afd35842e33"
MF = rdf.Namespace("http://www.w3.org/2001/sw/DataAccess/tests/test-manifest#")
PARTS = (("rdf-n-triples", "nt", 70), ("rdf-n-quads", "nq", 87), ("rdf-turtle", "ttl", 313))


def term(value):
    # RDF 1.1: simple strings have datatype xsd:string and language tags
    # compare case-insensitively. Do not canonicalize numeric lexical forms.
    if isinstance(value, rdf.Literal):
        if value.language:
            return rdf.Literal(str(value), lang=value.language.lower(), normalize=False)
        if value.datatype == rdf.XSD.string:
            return rdf.Literal(str(value), normalize=False)
    return value


def graph(text, fmt, base=None):
    if fmt != "nq":
        out = rdf.Graph()
        for s, p, o in rdf.Graph().parse(data=text, format=fmt, publicID=base):
            out.add((s, p, term(o)))
        return out
    # A shared blank label may appear as both a subject and graph name. Encode
    # each quad as a fresh statement node, without inventing a default graph IRI.
    data = rdf.Dataset()
    data.parse(data=text, format="nquads")
    out = rdf.Graph()
    for s, p, o, g in data.quads((None, None, None, None)):
        row = rdf.BNode()
        for key, value in [("s", s), ("p", p), ("o", o), ("g", g)]:
            if key != "g" or value != data.default_context.identifier:
                out.add((row, rdf.URIRef("urn:quad:" + key), term(value)))
    return out


def fixture(directory, uri):
    parsed = urlparse(uri)
    if parsed.scheme != "file" or parsed.netloc:
        raise ValueError("fixture must be local")
    path = Path(urllib.request.url2pathname(parsed.path)).resolve(strict=True)
    if not path.is_relative_to(directory):
        raise ValueError("fixture outside pinned suite")
    return path


def check(cli, action, fmt, kind, expected, base):
    text = action.read_bytes().decode("utf-8")
    negative = "Negative" in kind
    request = {"op": "parse", "text": text, "format": fmt}
    if base is not None:
        request["base"] = base
    response = call(cli, request)
    candidate = response["ok"]
    if not candidate and response["stage"] != "rdf":
        raise RuntimeError("candidate failed outside parser: " + response["stage"])
    case = {"kind": kind, "negative": negative, "accepted": candidate,
            "status": "pass" if candidate != negative else "fail"}
    if not candidate:
        case["diagnostic"] = response["message"][:160]
    try:
        ref = graph(text, fmt, base)
    except Exception as e:
        ref = None
        case["referenceError"] = type(e).__name__
    if candidate:
        actual = graph(response["result"]["nquads"], "nq" if fmt == "nq" else "nt")
        if expected:
            case["expectedGraph"] = isomorphic(actual, graph(expected.read_bytes(), "nt"))
            if not case["expectedGraph"]:
                case["status"] = "fail"
        case["reference"] = ("rejected" if ref is None else
                             "match" if isomorphic(actual, ref) else "different")
    else:
        case["reference"] = "bothRejected" if ref is None else "accepted"
    return case


def main():
    args = arguments(REV)
    logging.getLogger("rdflib").setLevel(logging.ERROR)
    cases = []
    for directory, fmt, count in PARTS:
        root = args.checkout / "rdf" / "rdf11" / directory
        manifest = root / "manifest.ttl"
        g = rdf.Graph().parse(manifest, format="turtle")
        root_node, = g.subjects(rdf.RDF.type, MF.Manifest)
        entries = list(g.items(g.value(root_node, MF.entries)))
        if len(entries) != count or len(set(entries)) != count:
            raise ValueError(f"unexpected {fmt} manifest size: {len(entries)}")
        base = g.value(root_node, MF.assumedTestBase)
        for entry in entries:
            case = {"id": directory + "/" + entry.split("#")[-1], "format": fmt}
            kind = str(g.value(entry, rdf.RDF.type)).split("#")[-1]
            action = fixture(root, g.value(entry, MF.action))
            result = g.value(entry, MF.result)
            expected = fixture(root, result) if result is not None else None
            uri = urljoin(str(base), action.name) if base else None
            if kind.endswith("Eval") and not expected and "Negative" not in kind:
                raise ValueError("missing expected graph")
            try:
                case.update(check(args.cli, action, fmt, kind, expected, uri))
            except Exception as e:
                case.update(status="fail", error=type(e).__name__, diagnostic=str(e)[:160])
            cases.append(case)
    refs = dict(Counter(c.get("reference", "error") for c in cases))
    print("RDFLib:", refs)
    return save(args, REV, cases, reference=refs)


if __name__ == "__main__":
    raise SystemExit(main())
