-- Keep Cozy evidence separate and retain raw records when inferred duplicates match.
-- sales is large and always in use: add the checks NOT VALID (no table scan) and give up
-- quickly if the table lock is not free. VALIDATE CONSTRAINT runs by hand after deploy;
-- the partial index is built CONCURRENTLY in 0064.
SET LOCAL lock_timeout = '15s';
ALTER TABLE sales DROP CONSTRAINT sales_source_check;
ALTER TABLE sales ADD CONSTRAINT sales_source_check
    CHECK (source IN ('collector', 'mesowatch', 'cozy')) NOT VALID;
ALTER TABLE sales DROP CONSTRAINT sales_evidence_check;
ALTER TABLE sales ADD CONSTRAINT sales_evidence_check CHECK (
    (source='collector' AND shop_id IS NOT NULL AND slot IS NOT NULL AND price IS NOT NULL
     AND bundle IS NOT NULL AND bundle>0 AND observation_id IS NOT NULL AND position IS NOT NULL
     AND source_key IS NULL AND source_price IS NULL)
    OR (source IN ('mesowatch','cozy') AND source_key IS NOT NULL AND source_price IS NOT NULL
     AND source_price>0 AND source_price<'Infinity'::float8
     AND source_unit IN ('item','set') AND external_shop_id IS NOT NULL AND source_payload IS NOT NULL
     AND shop_id IS NULL AND observation_id IS NULL AND slot IS NULL
     AND price IS NULL AND bundle IS NULL AND quantity IS NULL AND position IS NULL)
) NOT VALID;

CREATE TABLE cozy_sale_matches (
    cozy_sale_id bigint PRIMARY KEY REFERENCES sales(id) ON DELETE CASCADE,
    canonical_sale_id bigint NOT NULL UNIQUE REFERENCES sales(id) ON DELETE CASCADE,
    item_id integer NOT NULL REFERENCES items(id),
    delta_seconds double precision NOT NULL CHECK(delta_seconds BETWEEN 0 AND 21600),
    rule text NOT NULL DEFAULT 'owner_price_6h_v1',
    matched_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX cozy_sale_matches_item_idx ON cozy_sale_matches(item_id);

CREATE OR REPLACE VIEW market_sales AS
    SELECT s.*, COALESCE(s.source_price,market_unit_price(s.item_id,s.price,s.bundle)) AS unit_price,
           COALESCE(s.source_unit,market_price_unit(s.item_id)) AS unit_basis,
           COALESCE(s.shop_id,-s.external_shop_id) AS grouping_shop_id
    FROM sales s
    WHERE NOT EXISTS(SELECT 1 FROM cross_source_sale_matches m WHERE m.external_sale_id=s.id)
      AND NOT EXISTS(SELECT 1 FROM cozy_sale_matches m WHERE m.cozy_sale_id=s.id);
