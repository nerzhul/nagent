//! Deterministic topological order (Kahn's algorithm) over the
//! blueprint graph (plan 1796228370881 §3).

use std::collections::{BTreeSet, HashMap, HashSet};

use crate::model::Graph;

/// Return the node ids in topological order (dependencies first).
/// Ties are broken by the node's index in `graph.nodes`, so the order
/// is deterministic for a given graph. On a cycle, returns the ids
/// involved in the cycle as a comma-separated string.
pub fn topo_order(graph: &Graph) -> Result<Vec<String>, String> {
    let mut indegree: HashMap<&str, usize> = HashMap::new();
    let mut successors: HashMap<&str, Vec<&str>> = HashMap::new();
    for n in &graph.nodes {
        indegree.entry(n.id.as_str()).or_insert(0);
        successors.entry(n.id.as_str()).or_default();
    }
    for e in &graph.edges {
        *indegree.entry(e.to.as_str()).or_insert(0) += 1;
        successors
            .entry(e.from.as_str())
            .or_default()
            .push(e.to.as_str());
    }
    let index_of: HashMap<&str, usize> = graph
        .nodes
        .iter()
        .enumerate()
        .map(|(i, n)| (n.id.as_str(), i))
        .collect();
    let mut ready: BTreeSet<(usize, &str)> = indegree
        .iter()
        .filter(|&(_, &d)| d == 0)
        .map(|(&id, _)| (index_of[id], id))
        .collect();
    let mut order: Vec<String> = Vec::with_capacity(graph.nodes.len());
    let mut done: HashSet<&str> = HashSet::new();
    while let Some((_, id)) = ready.iter().next().copied() {
        ready.remove(&(index_of[id], id));
        if !done.insert(id) {
            continue;
        }
        order.push(id.to_string());
        if let Some(succs) = successors.get(id) {
            for &s in succs {
                let d = indegree.get_mut(s).unwrap();
                *d -= 1;
                if *d == 0 {
                    ready.insert((index_of[s], s));
                }
            }
        }
    }
    if order.len() != graph.nodes.len() {
        let cycle: Vec<String> = indegree
            .iter()
            .filter(|&(_, &d)| d > 0)
            .map(|(&id, _)| id.to_string())
            .collect();
        return Err(cycle.join(", "));
    }
    Ok(order)
}

/// Group the nodes into dependency **waves**: every node of wave `n`
/// only depends on nodes of waves `< n`, so all members of a wave can
/// run concurrently. Ties keep the `topo_order` ordering so a run stays
/// deterministic. On a cycle, returns the same comma-separated list as
/// [`topo_order`].
pub fn topo_waves(graph: &Graph) -> Result<Vec<Vec<String>>, String> {
    let order = topo_order(graph)?;
    let mut depth: HashMap<String, usize> = HashMap::new();
    for id in &order {
        let mut d = 0usize;
        for e in graph.edges.iter().filter(|e| &e.to == id) {
            d = d.max(depth.get(&e.from).copied().unwrap_or(0) + 1);
        }
        depth.insert(id.clone(), d);
    }
    let mut waves: Vec<Vec<String>> = Vec::new();
    for id in order {
        let d = depth[&id];
        if waves.len() <= d {
            waves.resize_with(d + 1, Vec::new);
        }
        waves[d].push(id);
    }
    Ok(waves)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Edge, Node, Position};

    fn node(id: &str) -> Node {
        Node {
            id: id.into(),
            type_: "input.text".into(),
            name: id.into(),
            position: Position::default(),
            config: serde_json::json!({}),
        }
    }

    fn edge(id: &str, from: &str, to: &str) -> Edge {
        Edge {
            id: id.into(),
            from: from.into(),
            from_port: "out".into(),
            to: to.into(),
            to_port: "input".into(),
        }
    }

    #[test]
    fn linear_order() {
        let g = Graph {
            version: 1,
            nodes: vec![node("c"), node("a"), node("b")],
            edges: vec![edge("e1", "a", "b"), edge("e2", "b", "c")],
        };
        assert_eq!(topo_order(&g).unwrap(), vec!["a", "b", "c"]);
    }

    #[test]
    fn cycle_detected() {
        let g = Graph {
            version: 1,
            nodes: vec![node("a"), node("b")],
            edges: vec![edge("e1", "a", "b"), edge("e2", "b", "a")],
        };
        let err = topo_order(&g).unwrap_err();
        assert!(err.contains('a') && err.contains('b'));
    }

    #[test]
    fn diamond_is_deterministic() {
        let g = Graph {
            version: 1,
            nodes: vec![node("top"), node("l"), node("r"), node("bottom")],
            edges: vec![
                edge("e1", "top", "l"),
                edge("e2", "top", "r"),
                edge("e3", "l", "bottom"),
                edge("e4", "r", "bottom"),
            ],
        };
        let order = topo_order(&g).unwrap();
        assert_eq!(order.first().unwrap(), "top");
        assert_eq!(order.last().unwrap(), "bottom");
        assert_eq!(topo_order(&g).unwrap(), order);
    }

    #[test]
    fn diamond_splits_into_waves() {
        let g = Graph {
            version: 1,
            nodes: vec![node("top"), node("l"), node("r"), node("bottom")],
            edges: vec![
                edge("e1", "top", "l"),
                edge("e2", "top", "r"),
                edge("e3", "l", "bottom"),
                edge("e4", "r", "bottom"),
            ],
        };
        let waves = topo_waves(&g).unwrap();
        assert_eq!(waves.len(), 3);
        assert_eq!(waves[0], vec!["top"]);
        assert_eq!(waves[1], vec!["l", "r"]);
        assert_eq!(waves[2], vec!["bottom"]);
    }

    #[test]
    fn independent_nodes_share_one_wave() {
        let g = Graph {
            version: 1,
            nodes: vec![node("a"), node("b"), node("c")],
            edges: vec![],
        };
        let waves = topo_waves(&g).unwrap();
        assert_eq!(waves, vec![vec!["a".to_string(), "b".into(), "c".into()]]);
    }

    #[test]
    fn cycle_reported_by_waves() {
        let g = Graph {
            version: 1,
            nodes: vec![node("a"), node("b")],
            edges: vec![edge("e1", "a", "b"), edge("e2", "b", "a")],
        };
        assert!(topo_waves(&g).is_err());
    }
}
