//! `@rfsmart/taggart-cluster-laws`: the laws kernel/cluster ships.
//!
//! `law/cluster-writes` narrows what the similarity vocabulary may say. The
//! grants already keep it empirical; this law keeps `extractor:cluster`
//! typing only clusters, keeps cluster identities continuing only as
//! clusters, and keeps similarity and membership off content without
//! lineage (README D8, D9).

use taggart_law_sdk::{query, unknown, Failure, Laws};
use taggart_model::io::AdmitInput;
use taggart_model::Verdict;

const CLUSTER: &str = "Cluster";
const EXTRACTOR: &str = "extractor:cluster";

struct ClusterLaws;

fn is_cluster_type(t: &str) -> bool {
    t == CLUSTER || query::extends(t, CLUSTER)
}

fn is_cluster(node: &str) -> bool {
    query::types(node).iter().any(|t| t == CLUSTER)
}

/// `law/cluster-writes`.
fn cluster_writes(a: AdmitInput) -> Verdict {
    let w = &a.write;
    if w.retract {
        return Verdict::Pass;
    }
    let object = w.claim.object_id();
    match w.key.relation.as_str() {
        "IS" if w.source == EXTRACTOR && !is_cluster_type(&object) => {
            Verdict::reject(format!("{EXTRACTOR} types nodes only as a Cluster, not as {object}"))
        }
        "CONTINUES-AS" => {
            let subject = w.claim.subject_id();
            match (is_cluster(&subject), is_cluster(&object)) {
                (true, false) => Verdict::reject(format!("cluster {subject} can continue only as a cluster, and {object} is not one")),
                (false, true) => Verdict::reject(format!("only a cluster can continue as cluster {object}, and {subject} is not one")),
                _ => Verdict::Pass,
            }
        }
        r @ ("SIMILAR-TO" | "IN") => {
            let broken = match &w.anchor {
                Some(p) => query::lineage(&p.node, &p.rev).broken,
                None if w.lineage => None,
                None => Some(format!("{} has no lineage to genesis", w.source)),
            };
            match broken {
                None => Verdict::Pass,
                Some(why) => Verdict::reject(format!("{r} rests only on content with lineage to genesis: {why}")),
            }
        }
        _ => Verdict::Pass,
    }
}

impl Laws for ClusterLaws {
    fn admit(law: &str, a: AdmitInput) -> Result<Verdict, Failure> {
        match law {
            "law/cluster-writes" => Ok(cluster_writes(a)),
            _ => Err(unknown(law)),
        }
    }
}

taggart_law_sdk::laws!(ClusterLaws);
