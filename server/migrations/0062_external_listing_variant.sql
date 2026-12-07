ALTER TABLE external_market_listings ADD COLUMN variant_id bigint REFERENCES equipment_variants(id);
