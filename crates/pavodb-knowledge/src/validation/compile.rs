use super::*;
use oxrdf::Term;

fn iri(v: &str) -> Result<String> {
    if v.starts_with('<') {
        Ok(v.to_string())
    } else {
        Err(invalid("shape parameter must be an IRI"))
    }
}
fn external(v: &str) -> Result<String> {
    if v.starts_with("_:") {
        Err(invalid("shape and data blank nodes must be disjoint"))
    } else {
        Ok(v.into())
    }
}

// A blank path expression is not itself a shape. Check its structure only
// when a shape uses it via sh:path. Other SHACL predicates still require
// compilation, including any target or constraint on the same blank node.
fn starts_shape(id: &str, predicate: &str) -> bool {
    let Some(name) = short(predicate) else {
        return false;
    };
    // A data node may carry sh:nodeShape metadata in a combined document.
    // It is neither a Core target nor a constraint. Still reject it when
    // attached to an actual shape, like any other unsupported predicate.
    if name == "nodeShape" {
        return false;
    }
    !(id.starts_with("_:")
        && matches!(
            name,
            "inversePath"
                | "alternativePath"
                | "zeroOrMorePath"
                | "oneOrMorePath"
                | "zeroOrOnePath"
        ))
}

#[derive(Default)]
struct Declarations {
    node: bool,
    property: bool,
    implicit_target: bool,
}

impl Declarations {
    fn read(g: &Graph<'_>, id: &str, extended: bool, b: &Budget) -> Result<Self> {
        let Some(types) = g.out[id].get(TYPE) else {
            return Ok(Self::default());
        };
        // SHACL 2.1.3.3 checks both memberships in the shapes graph.
        // The journal profile must replay its original direct-type rules.
        let instance = |class: &str| {
            if types.contains(class) {
                Ok(true)
            } else if extended && g.values(class, SUB_CLASS, true).next().is_some() {
                g.instance(id, class, b)
            } else {
                Ok(false)
            }
        };
        let node = instance("<http://www.w3.org/ns/shacl#NodeShape>")?;
        let property = instance("<http://www.w3.org/ns/shacl#PropertyShape>")?;
        let implicit_target = (!extended || node || property)
            && instance("<http://www.w3.org/2000/01/rdf-schema#Class>")?;
        Ok(Self {
            node,
            property,
            implicit_target,
        })
    }
}

fn compile_shape(
    g: &Graph<'_>,
    id: &str,
    declared: Declarations,
    extended: bool,
    b: &Budget,
) -> Result<Shape> {
    let mut targets = Targets::default();
    let mut constraints = vec![];
    let mut links = vec![];
    let mut disabled = false;
    let mut severity = sh("Violation");
    let mut property = None;
    let mut qualifier = None;
    let mut pattern = None;
    let mut flags = None;
    let mut disjoint = None;
    let mut qualified_count = false;
    let mut closed = None;
    let mut ignored = None;
    for (&p, values) in &g.out[id] {
        b.tick(1 + values.len())?;
        if p == TYPE {
            if declared.implicit_target {
                targets.classes.insert(iri(id)?);
            }
            continue;
        }
        let Some(field) = short(p) else {
            continue;
        };
        if values.len() > 1
            && !matches!(
                field,
                "targetNode"
                    | "targetSubjectsOf"
                    | "targetObjectsOf"
                    | "targetClass"
                    | "property"
                    | "node"
                    | "not"
                    | "and"
                    | "or"
                    | "xone"
                    | "class"
                    | "hasValue"
                    | "equals"
                    | "disjoint"
                    | "lessThan"
                    | "lessThanOrEquals"
                    | "message"
                    | "name"
                    | "description"
            )
        {
            return Err(invalid(format!("multiple sh:{field} values on {id}")));
        }
        for &v in values {
            b.charge(128 + v.len())?;
            let test = match field {
                "targetNode" => {
                    targets.nodes.insert(external(v)?);
                    continue;
                }
                "targetClass" => {
                    targets.classes.insert(iri(v)?);
                    continue;
                }
                "targetSubjectsOf" => {
                    targets.subjects.insert(iri(v)?);
                    continue;
                }
                "targetObjectsOf" => {
                    targets.objects.insert(iri(v)?);
                    continue;
                }
                "path" => {
                    property = Some(ShapePath::compile(g, v, extended, b)?);
                    continue;
                }
                "property" => {
                    links.push(v.to_owned());
                    continue;
                }
                "node" | "not" => Test::Reference(vec![v.to_owned()]),
                "and" | "or" | "xone" => Test::Reference(g.ordered_list(v, b)?),
                "closed" => {
                    closed = Some(types::boolean(v)?);
                    continue;
                }
                "ignoredProperties" => {
                    let list = g.list(v, b)?;
                    for predicate in &list {
                        b.tick(1)?;
                        if !predicate.starts_with('<') {
                            return Err(invalid("sh:ignoredProperties requires a list of IRIs"));
                        }
                    }
                    ignored = Some(list);
                    continue;
                }
                "severity" => {
                    severity = iri(v)?;
                    continue;
                }
                "deactivated" => {
                    disabled = types::boolean(v)?;
                    continue;
                }
                "message" | "description" | "name" | "order" | "group" => continue,
                "minCount" | "maxCount" | "minLength" | "maxLength" => {
                    Test::Count(types::count(v)?)
                }
                "pattern" => {
                    pattern = Some(v);
                    continue;
                }
                "flags" => {
                    flags = Some(v);
                    continue;
                }
                "qualifiedValueShape" => {
                    qualifier = Some(v);
                    continue;
                }
                "qualifiedValueShapesDisjoint" => {
                    disjoint = Some(types::boolean(v)?);
                    continue;
                }
                "qualifiedMinCount" | "qualifiedMaxCount" => {
                    qualified_count = true;
                    Test::Count(types::count(v)?)
                }
                "class" => Test::Class(iri(v)?),
                "datatype" => {
                    types::datatype(v)?;
                    Test::Datatype(v.into())
                }
                "nodeKind" => {
                    let kind = short(v).ok_or_else(|| invalid("invalid sh:nodeKind"))?;
                    if !matches!(
                        kind,
                        "IRI"
                            | "BlankNode"
                            | "Literal"
                            | "BlankNodeOrIRI"
                            | "BlankNodeOrLiteral"
                            | "IRIOrLiteral"
                    ) {
                        return Err(invalid("unsupported sh:nodeKind"));
                    }
                    Test::Kind(kind.into())
                }
                "hasValue" => Test::Contains(external(v)?),
                "equals" => Test::Pair(Pair::Equals, iri(v)?),
                "disjoint" => Test::Pair(Pair::Disjoint, iri(v)?),
                "lessThan" => Test::Pair(Pair::LessThan, iri(v)?),
                "lessThanOrEquals" => Test::Pair(Pair::LessThanOrEquals, iri(v)?),
                // W3C uniqueLang-002 requires the literal true, not its
                // value-equivalent lexical variant "1"^^xsd:boolean.
                "uniqueLang" => Test::UniqueLang(types::boolean(v)? && v.starts_with("\"true\"")),
                "in" => Test::In(g.list(v, b)?),
                "languageIn" => {
                    let mut tags = BTreeSet::new();
                    for tag in g.list(v, b)? {
                        let Term::Literal(l) = model::term(&tag, true)? else {
                            return Err(invalid("invalid language range"));
                        };
                        if l.datatype().as_str() != "http://www.w3.org/2001/XMLSchema#string"
                            || l.value().is_empty()
                        {
                            return Err(invalid("invalid language range"));
                        }
                        tags.insert(l.value().to_ascii_lowercase());
                    }
                    Test::Language(tags)
                }
                "minInclusive" | "minExclusive" | "maxInclusive" | "maxExclusive" => {
                    let value = model::term(v, true)?;
                    if !types::bound(&value) {
                        return Err(invalid("range bound must be integer, decimal or dateTime"));
                    }
                    Test::Bound(value)
                }
                _ => return Err(invalid(format!("unsupported SHACL predicate {p}"))),
            };
            let component = sh(&format!(
                "{}{}ConstraintComponent",
                field[..1].to_ascii_uppercase(),
                &field[1..]
            ));
            constraints.push(Constraint {
                field: field.into(),
                component,
                test,
            });
        }
    }
    if (declared.node && property.is_some())
        || (declared.property && property.is_none())
        || (property.is_none()
            && constraints.iter().any(|c| {
                matches!(
                    c.field.as_str(),
                    "minCount" | "maxCount" | "uniqueLang" | "lessThan" | "lessThanOrEquals"
                )
            }))
    {
        return Err(invalid("incompatible node and property shape parameters"));
    }
    if let Some(raw) = pattern {
        constraints.push(Constraint {
            field: "pattern".into(),
            component: sh("PatternConstraintComponent"),
            test: Test::Pattern(pattern::Pattern::compile(raw, flags, b)?),
        });
    } else if flags.is_some() {
        return Err(invalid("sh:flags requires sh:pattern"));
    }
    let qualified = match (qualifier, qualified_count, disjoint) {
        (None, false, None) => None,
        // Node shapes cannot carry sh:qualifiedValueShape. A bound or
        // the optional flag alone cannot instantiate either component.
        // Their lexical types have already been checked above.
        (None, _, _) if property.is_none() => {
            constraints
                .retain(|c| !matches!(c.field.as_str(), "qualifiedMinCount" | "qualifiedMaxCount"));
            None
        }
        (Some(target), true, exclude) if property.is_some() => {
            Some(Qualified::new(g, id, target, exclude.unwrap_or(false), b)?)
        }
        _ => {
            return Err(invalid(
                "qualified counts require a property shape, sh:qualifiedValueShape and a bound",
            ));
        }
    };
    if ignored.is_some() && closed.is_none() {
        return Err(invalid("sh:ignoredProperties requires sh:closed"));
    }
    if closed.is_some() && property.is_some() {
        // Checking a value node's own outgoing edges would require more
        // than the two endpoints used by incremental validation.
        return Err(invalid("sh:closed is supported only on node shapes"));
    }
    if closed == Some(true) {
        let mut allowed = ignored.unwrap_or_default();
        let path = sh("path");
        for link in &links {
            b.tick(1)?;
            let predicate = g.one(link, &path)?;
            // Only a directly named IRI permits a forward predicate.
            if predicate.starts_with('<') {
                b.charge(80 + predicate.len())?;
                allowed.insert(predicate.into());
            }
        }
        constraints.push(Constraint {
            field: "closed".into(),
            component: sh("ClosedConstraintComponent"),
            test: Test::Closed(allowed),
        });
    }
    Ok(Shape {
        id: id.into(),
        property,
        qualified,
        targets,
        links,
        severity,
        disabled,
        constraints,
    })
}

// Bound both compiler and evaluator stack depth. Cache the longest suffix,
// not just a visited flag: a shared suffix can also be reached by a longer path.
const MAX_DEPTH: usize = 16;

fn check_depth<'a>(
    shape: &'a Shape,
    items: &'a BTreeMap<String, Shape>,
    heights: &mut BTreeMap<&'a str, Option<usize>>,
    depth: usize,
    budget: &Budget,
) -> Result<usize> {
    budget.tick(1)?;
    if depth >= MAX_DEPTH {
        return Err(invalid("SHACL shape nesting exceeds 16 shapes"));
    }
    if let Some(height) = heights.get(shape.id.as_str()) {
        return height.ok_or_else(|| invalid("cyclic SHACL shape reference"));
    }
    budget.charge(80)?;
    heights.insert(&shape.id, None);
    let mut height = 1;
    for link in &shape.links {
        let child = items
            .get(link)
            .filter(|s| s.property.is_some())
            .ok_or_else(|| invalid("missing or invalid sh:property shape"))?;
        height = height.max(1 + check_depth(child, items, heights, depth + 1, budget)?);
    }
    if let Some(q) = &shape.qualified {
        for id in q.references() {
            let child = items
                .get(id)
                .ok_or_else(|| invalid("missing qualified shape reference"))?;
            height = height.max(1 + check_depth(child, items, heights, depth + 1, budget)?);
        }
    }
    for c in &shape.constraints {
        if let Test::Reference(ids) = &c.test {
            for id in ids {
                let child = items
                    .get(id)
                    .ok_or_else(|| invalid("missing SHACL shape reference"))?;
                if c.field == "node" && child.property.is_some() {
                    return Err(invalid("sh:node requires a node shape"));
                }
                height = height.max(1 + check_depth(child, items, heights, depth + 1, budget)?);
            }
        }
    }
    if height > MAX_DEPTH {
        return Err(invalid("SHACL shape nesting exceeds 16 shapes"));
    }
    heights.insert(&shape.id, Some(height));
    Ok(height)
}

impl Shapes {
    pub fn compile<'a>(facts: impl IntoIterator<Item = &'a Fact>, budget: &Budget) -> Result<Self> {
        Self::compile_profile(facts, false, budget)
    }

    pub(super) fn compile_profile<'a>(
        facts: impl IntoIterator<Item = &'a Fact>,
        extended: bool,
        budget: &Budget,
    ) -> Result<Self> {
        budget.check()?;
        let g = Graph::new(facts, budget)?;
        let mut compiled = BTreeMap::new();
        for (&id, values) in &g.out {
            budget.tick(1 + values.len())?;
            let declared = Declarations::read(&g, id, extended, budget)?;
            if declared.node || declared.property || values.keys().any(|p| starts_shape(id, p)) {
                compiled.insert(
                    id.into(),
                    compile_shape(&g, id, declared, extended, budget)?,
                );
            }
        }
        if compiled.is_empty() {
            return Err(invalid("no SHACL shapes found"));
        }
        let mut heights = BTreeMap::new();
        let mut nested = false;
        for shape in compiled.values() {
            check_depth(shape, &compiled, &mut heights, 0, budget)?;
            nested |= shape.qualified.is_some()
                || (shape.property.is_some() && !shape.links.is_empty())
                || shape
                    .constraints
                    .iter()
                    .any(|c| matches!(c.test, Test::Reference(_)));
        }
        budget.check()?;
        Ok(Self {
            items: compiled,
            nested,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph(text: &str) -> Result<Vec<Fact>> {
        let ttl = format!("@prefix : <urn:> . @prefix sh: <http://www.w3.org/ns/shacl#> . {text}");
        Ok(
            Document::parse_rdf(Format::Turtle, ttl.as_bytes(), None, &Budget::default())?
                .assertions
                .into_iter()
                .map(|a| a.fact)
                .collect(),
        )
    }

    #[test]
    fn conformance_checks_keep_visible_report_costs_and_nested_failures() -> Result<()> {
        let b = Budget::default();
        let shapes = graph(
            ":parent sh:targetNode :root ; sh:path :m ; sh:qualifiedValueShape :s ;
                sh:qualifiedMinCount 1 .
             :s sh:closed true ; sh:property :a, :b .
             :a sh:path (:p :q) ; sh:in () .
             :b sh:path :z ; sh:minCount 1 .
             :off sh:deactivated true ; sh:in () .",
        )?;
        let facts = graph(":root :m :f . :f :p :mid . :mid :q :u, :v .")?;
        let data = Graph::new(&facts, &b)?;
        let program = Shapes::compile_profile(&shapes, true, &b)?;
        let s = &program.items["<urn:s>"];
        let (visible, charges) = b.metered();
        let mut results = Vec::<Violation<ShapePath>>::new();
        assert!(!s.inspect(&program, "<urn:f>", &data, Some(&mut results), &visible)?);
        assert_eq!(results.len(), 4);
        let hidden = |budget: &Budget| s.conforms(&program, "<urn:f>", &data, budget);
        let (steps, bytes) = charges.used();
        let (exact, actual) = Budget::new(steps, bytes).metered();
        assert!(!hidden(&exact)?);
        assert_eq!(actual.used(), (steps, bytes));
        for limited in [Budget::new(steps - 1, bytes), Budget::new(steps, bytes - 1)] {
            assert_eq!(hidden(&limited).unwrap_err().stage, "budget");
        }
        assert!(program.items["<urn:off>"].conforms(&program, "<urn:f>", &data, &b)?);
        let outer = Shapes::validate_with_paths(&shapes, &facts, &b)?;
        assert_eq!(outer.results.len(), 1);
        assert_eq!(outer.results[0].source_shape, "<urn:parent>");
        Ok(())
    }

    #[test]
    fn hidden_property_checks_keep_earlier_violations_and_later_errors() -> Result<()> {
        let b = Budget::default();
        let shapes = graph(
            ":outer sh:targetNode :f ; sh:node :inner .
             :inner sh:property :a, :b .
             :a sh:path :required ; sh:minCount 1 .
             :b sh:path :left ; sh:lessThan :right .",
        )?;
        let program = Shapes::compile(&shapes, &b)?;
        let report = program.validate(&graph(":f :left 0 ; :right 1 .")?, &b)?;
        assert_eq!(report.results.len(), 1);
        assert_eq!(report.results[0].source_shape, "<urn:outer>");
        let invalid = graph(":f :left 1e4 ; :right 1 .")?;
        assert_eq!(
            program.validate(&invalid, &b).unwrap_err().stage,
            "knowledge"
        );
        Ok(())
    }

    #[test]
    fn detached_path_expressions_are_not_shapes() -> Result<()> {
        let b = Budget::default();
        let shapes = graph(
            ":S a sh:NodeShape ; sh:targetNode :i, :j ; sh:class :C .
             _:x sh:inversePath _:y . _:y sh:zeroOrMorePath ( _:y ) ; sh:zeroOrOnePath [] .
             _:z sh:alternativePath ( :p ) . _:k sh:oneOrMorePath [] .",
        )?;
        let compiled = Shapes::compile(&shapes, &b)?;
        assert_eq!(compiled.items.len(), 1);
        let report = compiled.validate(&graph(":i a :C .")?, &b)?;
        assert!(!report.conforms);
        assert_eq!(report.results.len(), 1);
        assert_eq!(report.results[0].focus_node, "<urn:j>");
        assert_eq!(report.results[0].value.as_deref(), Some("<urn:j>"));
        assert_eq!(report.results[0].source_shape, "<urn:S>");
        Ok(())
    }

    #[test]
    fn referenced_paths_and_shapes_still_fail_closed() -> Result<()> {
        for invalid in [
            ":S sh:path [ sh:alternativePath ( :p :q ) ] .",
            ":S sh:path [ sh:oneOrMorePath :p ] .",
            ":S sh:path [ sh:zeroOrOnePath :p ] .",
            ":S sh:path [ sh:zeroOrMorePath :p ] .",
            ":S sh:path [ sh:inversePath [ sh:inversePath :p ] ] .",
            ":S sh:path [ sh:inversePath :p ; sh:alternativePath ( :p :q ) ] .",
            ":S sh:property [ sh:zeroOrOnePath :p ] .",
            "[] a sh:PropertyShape ; sh:zeroOrOnePath :p .",
            "[] sh:targetNode :i ; sh:alternativePath ( :q ) .",
            "[] sh:class :C ; sh:zeroOrMorePath :p .",
            ":S sh:targetNode :i . [] sh:unknownPath :p .",
            "[] sh:alternativePath ( :p :q ) .",
        ] {
            assert!(
                Shapes::compile(&graph(invalid)?, &Budget::default()).is_err(),
                "{invalid}"
            );
        }
        Ok(())
    }
}
