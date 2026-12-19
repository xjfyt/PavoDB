//! Named graphs are disjoint inference domains. A cached proof is a recipe
//! over scoped facts, never a reusable grant, source locator or evidence row.
use super::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProofRefresh {
    /// Graphs in the new view whose proof recipes were reused.
    pub reused: usize,
    /// Nonempty graphs in the new view requiring fresh rule evaluation.
    pub recomputed: usize,
}

#[derive(Default)]
struct Input {
    facts: Vec<Fact>,
    positions: Vec<usize>,
}

struct Previous<'a> {
    start: usize,
    proofs: &'a [Proof],
    conclusions: Vec<&'a Conclusion>,
}

type Saved<'a> = BTreeMap<&'a Option<String>, Previous<'a>>;

fn partitions<'a>(previous: &'a Inference, b: &Budget) -> Result<Saved<'a>> {
    b.tick(previous.proofs.len() + previous.conclusions.len())?;
    b.charge(previous.conclusions.len().saturating_mul(96))?;
    let mut entries = BTreeMap::new();
    let mut start = 0;
    for proofs in previous
        .proofs
        .chunk_by(|a, b| a.fact.graph == b.fact.graph)
    {
        b.check()?;
        entries.insert(
            &proofs[0].fact.graph,
            Previous {
                start,
                proofs,
                conclusions: vec![],
            },
        );
        start += proofs.len();
    }
    for c in &previous.conclusions {
        b.tick(1)?;
        entries
            .get_mut(&c.fact.graph)
            .ok_or_else(|| invalid("incomplete proof graph"))?
            .conclusions
            .push(c);
    }
    Ok(entries)
}

impl Previous<'_> {
    fn matches(&self, input: &Input, b: &Budget) -> Result<bool> {
        // Each original row contributes a different singleton support, even
        // for duplicate quads. Derived nodes follow all original inputs.
        b.tick(input.facts.len())?;
        Ok(self
            .proofs
            .iter()
            .take_while(|p| matches!(p.cause, Cause::Asserted { .. }))
            .map(|p| &p.fact)
            .eq(input.facts.iter()))
    }
    fn reuse(&self, input: &Input, output: &mut Inference, b: &Budget) -> Result<()> {
        let base = output.proofs.len();
        b.charge(input.positions.len().saturating_mul(64))?;
        let mut positions = BTreeMap::new();
        for (proof, &now) in self.proofs.iter().zip(&input.positions) {
            b.tick(1)?;
            let Cause::Asserted { evidence } = proof.cause else {
                return Err(invalid("invalid proof input"));
            };
            positions.insert(evidence, now);
        }
        let relocate = |old: usize| base + (old - self.start);
        for p in self.proofs {
            b.tick(1 + p.support.len())?;
            b.charge(256 + p.fact.size() + p.support.len().saturating_mul(64))?;
            let cause = match &p.cause {
                Cause::Asserted { evidence } => Cause::Asserted {
                    evidence: positions[evidence],
                },
                Cause::Derived { rule, parents } => Cause::Derived {
                    rule: *rule,
                    parents: parents.iter().copied().map(relocate).collect(),
                },
            };
            output.proofs.push(Proof {
                fact: p.fact.clone(),
                support: p.support.iter().map(|e| positions[e]).collect(),
                cause,
            });
        }
        for c in &self.conclusions {
            b.tick(1 + c.proofs.len())?;
            b.charge(128 + c.fact.size() + c.proofs.len().saturating_mul(8))?;
            output.conclusions.push(Conclusion {
                fact: c.fact.clone(),
                proofs: c.proofs.iter().copied().map(relocate).collect(),
            });
        }
        Ok(())
    }
}

impl Input {
    fn evaluate(self, output: &mut Inference, b: &Budget) -> Result<()> {
        let base = output.proofs.len();
        let (proofs, roots) =
            derive_indexed(self.positions.into_iter().zip(self.facts), &output.rules, b)?;
        for mut proof in proofs {
            b.tick(1)?;
            if let Cause::Derived { parents, .. } = &mut proof.cause {
                for i in parents {
                    *i += base;
                }
            }
            output.proofs.push(proof);
        }
        for mut root in roots {
            b.tick(1 + root.proofs.len())?;
            for i in &mut root.proofs {
                *i += base;
            }
            output.conclusions.push(root);
        }
        Ok(())
    }
}

impl Knowledge {
    /// Previous comes only from the private fields of a live index. Neither
    /// deserialized proofs nor caller-constructed Inference objects are trusted.
    pub(crate) fn infer_graphs(
        &self,
        view: &View,
        rules: &RuleSet,
        previous: Option<&Inference>,
        b: &Budget,
    ) -> Result<(Inference, ProofRefresh)> {
        b.check()?;
        rules.check()?;
        let evidence = self.evidence(view, b)?;
        let mut inputs = BTreeMap::<Option<String>, Input>::new();
        for (i, e) in evidence.iter().enumerate() {
            b.tick(1)?;
            let fact = e.scoped_fact();
            b.charge(288 + 2 * fact.size())?;
            let group = inputs.entry(fact.graph.clone()).or_default();
            group.facts.push(fact);
            group.positions.push(i);
        }
        let prior = match previous {
            Some(old)
                if old.view == *view
                    && old.rules == *rules
                    && self.changes(&old.checkpoint, 1).is_ok() =>
            {
                partitions(old, b)?
            }
            _ => BTreeMap::new(),
        };
        let mut out = Inference {
            checkpoint: self.head().clone(),
            view: view.clone(),
            rules: rules.clone(),
            evidence,
            proofs: vec![],
            conclusions: vec![],
        };
        let mut stats = ProofRefresh::default();
        for (graph, input) in inputs {
            if let Some(old) = prior.get(&graph)
                && old.matches(&input, b)?
            {
                old.reuse(&input, &mut out, b)?;
                stats.reused += 1;
            } else {
                input.evaluate(&mut out, b)?;
                stats.recomputed += 1;
            }
        }
        // Public lookup is keyed by the full quad, not by graph first.
        let n = out.conclusions.len();
        b.tick(n.saturating_mul(n.max(1).ilog2() as usize))?;
        out.conclusions.sort_unstable_by(|x, y| x.fact.cmp(&y.fact));
        b.check()?;
        Ok((out, stats))
    }
}
