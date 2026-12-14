# Replace Stooq backend of `get_stock_quote` with Twelve Data (Finnhub soft-fallback)

> **Superseded** by `.kilo/plans/1797281405596-consolidated-global-plan.md`
> §3.4 (2026-12-14) — the full plan (provider decision, config triple
> definition, startup guard, feature flags, tests, Finnhub soft-fallback,
> out-of-scope) lives there. Only the EU candidate survey — the decision
> record kept "so it is not re-litigated" — remains here. The full
> original is in the git history.

## EU candidate survey (recorded so it is not re-litigated)

| Candidate | EU-based? | Verdict |
| --- | --- | --- |
| Stooq (Poland) | yes | Already in use, Cloudflare-gated for the user — discarded. |
| ECB SDMX (`data-api.ecb.europa.eu`) | yes, official EU institution | Free, no key, datacenter-safe — but **FX only**, no equities / no indices. Out of scope for this agent. |
| Eurostat | yes | Macro-economic stats only. |
| Euronext / Deutsche Börse / LSE / BME APIs | yes | Paid, institutional onboarding. Tier "Delayed" gratuit d'Euronext trop limité pour du chat. |
| Investing.com (Chypre) | yes | Pas d'API publique ; `investpy` scraping instable, même problème Cloudflare que Stooq. |
| SimFin (Berlin) | yes | Tier gratuit, bulk CSV, pas de REST live. Pas adapté au chat. |
| Finnhub (fondé Helsinki) | partial | Tier gratuit 60 req/min, pas de plafond journalier, indices supportés. Heritage EU mais entité US côté ToS. **Soft fallback / option d'alternative**: si Twelve Data quotas devient contraignant, swap transparent (même shape `/quote?symbol=…&token=…`). |
| Twelve Data / FMP / Alpha Vantage | US | Twelve Data retenu pour 800 req/jour, 8 req/min et la doc propre. |

"UE" est une préférence, pas une contrainte RGPD — décision confirmée par
l'utilisateur. Pas d'option EU fair-use gratuite couvrant actions +
indices + datacenter-friendly n'existe à la date d'aujourd'hui.