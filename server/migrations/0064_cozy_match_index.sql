-- no-transaction
CREATE INDEX CONCURRENTLY IF NOT EXISTS sales_cozy_match_idx
    ON sales(item_id,source_seller,source_price,detected_at) WHERE source='cozy';
