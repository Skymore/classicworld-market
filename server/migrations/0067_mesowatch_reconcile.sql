-- no-transaction
-- The MesoWatch side also needs its source key for deterministic tie ranks.
-- Keep the predicate aligned with sale_matching::reconcile.
CREATE INDEX CONCURRENTLY IF NOT EXISTS sales_mesowatch_reconcile_idx
    ON sales (item_id, detected_at)
    INCLUDE (id, source_seller, source_price, source_unit, source_key)
    WHERE source = 'mesowatch' AND NULLIF(btrim(source_seller),'') IS NOT NULL
      AND source_price IS NOT NULL;
