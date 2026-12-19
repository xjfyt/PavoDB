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
fn path(g: &Graph<'_>, v: &str) -> Result<PropertyPath> {
    if v.starts_with('<') {
        return Ok(PropertyPath {
            predicate: v.into(),
            inverse: false,
        });
    }
    if !v.starts_with("_:") || g.out.get(v).is_none_or(|map| map.len() != 1) {
        return Err(invalid("unsupported SHACL property path"));
    }
    let predicate = iri(g.one(v, &sh("inversePath"))?)?;
    Ok(PropertyPath {
        predicate,
        inverse: true,
    })
}

fn compile_shape(g: &Graph<'_>, id: &str, b: &Budget) -> Result<Shape> {
    let mut targets = Targets::default();
    let mut constraints = vec![];
    let mut links = vec![];
    let mut disabled = false;
    let mut severity = sh("Violation");
    let mut property = None;
    let mut typed_node = false;
    let mut typed_property = false;
    for (&p, values) in &g.out[id] {
        b.tick(1 + values.len())?;
        if p == TYPE {
            typed_node = values.contains(sh("NodeShape").as_str());
            typed_property = values.contains(sh("PropertyShape").as_str());
            if values.contains("<http://www.w3.org/2000/01/rdf-schema#Class>") {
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
                    | "class"
                    | "hasValue"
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
                    property = Some(path(g, v)?);
                    continue;
                }
                "property" => {
                    links.push(v.to_owned());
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
                    if !types::numeric(&value) {
                        return Err(invalid("range bound must be integer or decimal"));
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
    if (typed_node && property.is_some())
        || (typed_property && property.is_none())
        || (property.is_some() && !links.is_empty())
        || (property.is_none()
            && constraints
                .iter()
                .any(|c| matches!(c.field.as_str(), "minCount" | "maxCount" | "uniqueLang")))
    {
        return Err(invalid("incompatible node and property shape parameters"));
    }
    Ok(Shape {
        id: id.into(),
        property,
        targets,
        links,
        severity,
        disabled,
        constraints,
    })
}

impl Shapes {
    pub fn compile<'a>(facts: impl IntoIterator<Item = &'a Fact>, budget: &Budget) -> Result<Self> {
        budget.check()?;
        let g = Graph::new(facts, budget)?;
        let mut compiled = BTreeMap::new();
        for (&id, values) in &g.out {
            budget.tick(1 + values.len())?;
            if values
                .keys()
                .any(|p| short(p).is_some_and(|p| p != "inversePath"))
                || g.values(id, TYPE, false)
                    .any(|ty| matches!(short(ty), Some("NodeShape" | "PropertyShape")))
            {
                compiled.insert(id.into(), compile_shape(&g, id, budget)?);
            }
        }
        if compiled.is_empty() {
            return Err(invalid("no SHACL shapes found"));
        }
        for shape in compiled.values() {
            for target in &shape.links {
                budget.tick(1)?;
                if compiled
                    .get(target)
                    .is_none_or(|child| child.property.is_none())
                {
                    return Err(invalid("missing or invalid sh:property shape"));
                }
            }
        }
        budget.check()?;
        Ok(Self { items: compiled })
    }
}
