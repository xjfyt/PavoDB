"""Reference-comparator tests, require the pinned RDFLib environment."""
import unittest
from rdflib.compare import isomorphic

from rdf11 import graph
from support import rdf


class RdfIdentity(unittest.TestCase):
    def setUp(self):
        rdf.NORMALIZE_LITERALS = False

    def test_language_and_strings(self):
        def g(value):
            return graph('<urn:s> <urn:p> ' + value + ' .', "nt")
        self.assertTrue(isomorphic(g('"Cheers"@en-UK'), g('"Cheers"@en-uk')))
        self.assertTrue(isomorphic(g('"a"'), g('"a"^^<http://www.w3.org/2001/XMLSchema#string>')))
        self.assertFalse(isomorphic(g('"a"@en'), g('"A"@en')))
        suffix = '^^<http://www.w3.org/2001/XMLSchema#integer>'
        self.assertFalse(isomorphic(g('"01"' + suffix), g('"1"' + suffix)))

    def test_quad_graph_identity(self):
        def q(value):
            return graph(value, "nq")
        graph_a = q('_:x <urn:p> "v" _:x .')
        self.assertTrue(isomorphic(graph_a, q('_:y <urn:p> "v" _:y .')))
        self.assertFalse(isomorphic(graph_a, q('_:x <urn:p> "v" _:z .')))
        self.assertFalse(isomorphic(graph_a, q('_:x <urn:p> "v" .')))
        self.assertFalse(isomorphic(q('_:x <urn:p> "v" <urn:g> .'),
                                    q('_:x <urn:p> "v" <urn:h> .')))
