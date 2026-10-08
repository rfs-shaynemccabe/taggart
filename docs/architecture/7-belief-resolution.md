# 7. Belief resolution

- The **claim log** is the time series. The **belief graph** is a projection: resolve current belief per claim key, apply a confidence floor, and materialize the result.
- `as_of(T)` runs the same resolution over rows up to T.
- A resolution policy ranks contested claims by source reliability, confidence, recency, and explicit precedence.
- Projections are cached per `(policy_version, claim_key)`. Most keys resolve the same way under every policy.
- **Contested claims are never silently resolved.** A reader gets the resolved belief plus a `contested` flag, the crux if one is known, and the other side's claim. Agents act confidently only on uncontested ground.
