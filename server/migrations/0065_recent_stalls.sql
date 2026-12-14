-- no-transaction
-- The per-room index orders by channel and room before time. A market-wide
-- overview has no channel filter and otherwise visits every historical page.
CREATE INDEX CONCURRENTLY IF NOT EXISTS shops_recent_stalls_idx
    ON shops (world, stall_seen_at DESC) INCLUDE (channel, room, id, owner_character_id)
    WHERE channel IS NOT NULL AND room IS NOT NULL AND stall_seen_at IS NOT NULL;
