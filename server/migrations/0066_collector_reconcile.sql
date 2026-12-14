-- no-transaction
-- Large dirty batches otherwise walk sales_shop_idx and read the payload
-- pages of every collector sale before checking item_id. Match by item and
-- keep the fields needed for both external feeds in the index.
CREATE INDEX CONCURRENTLY IF NOT EXISTS sales_collector_reconcile_idx
    ON sales (item_id, detected_at)
    INCLUDE (id, observation_id, slot, shop_id, price, bundle, source_seller, source_unit)
    WHERE source = 'collector' AND shop_id IS NOT NULL;
