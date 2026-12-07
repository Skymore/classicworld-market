"""Convert Cozy's raw item sightings into conservative, replayable evidence."""
import hashlib
import json
import math


def digest(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True, ensure_ascii=False,
                                     separators=(',', ':'), allow_nan=False).encode()).hexdigest()


def valid_row(row, captured_at):
    at = row.get('at')
    price = row.get('unit_price')
    return (row.get('confirmed') is True and row.get('hand') is not True
            and isinstance(at, (int, float)) and math.isfinite(at)
            and 0 < at <= captured_at + 120
            and isinstance(price, (int, float)) and math.isfinite(price) and price > 0
            and isinstance(row.get('shop'), str) and bool(row['shop'].strip()))


def points(doc):
    item = doc['item_id']
    source_id = f"cozy:{doc['cozy_id']}"
    captured = doc['captured_at']
    unit = 'set' if item // 10000 == 207 else 'item'
    sales = {}
    listings = []
    for index, row in enumerate(doc['rows']):
        if not valid_row(row, captured):
            continue
        location = {'channel': row.get('channel'), 'room': row.get('fm_room'),
                    'text': row.get('map_name'), 'shop_title': row.get('shop_title')}
        seller = row['shop'].strip()  # Cozy publishes a character, not a shop name.
        if row.get('sold') is True and row.get('stock') == 0:
            # Cozy publishes no record ID. The observation time can move when
            # rescanned; a fixed seller/item/price/attributes key avoids replay.
            key = digest([item, seller, row['unit_price'], row.get('stats')])
            point = {'source_key': f'{source_id}:{key}', 'source_item_id': source_id,
                     'time': row['at'], 'kind': 'found_sold',
                     'unit_price': row['unit_price'], 'seller': seller,
                     'location': location, 'raw': row}
            old = sales.get(key)
            if old is None or point['time'] < old['time']:
                sales[key] = point
        elif row.get('sold') is False and isinstance(row.get('stock'), (int, float)) and row['stock'] > 0:
            listings.append({'source_key': digest([source_id, captured, index]),
                             'source_item_id': source_id, 'time': row['at'],
                             'generated_at': captured, 'unit_price': row['unit_price'],
                             'seller': seller, 'location': location, 'up': True, 'raw': row})
    return {'version': 1, 'source': 'cozy', 'world': 'Windia',
            'generated_at': captured,
            'manifest': {'cozy_id': doc['cozy_id'], 'raw_points_only': True,
                         'identity': 'item_character_exact_price_stats_v1'},
            'items': [{'source_item_id': source_id, 'item_id': item,
                       'name_en': doc['name_en'], 'unit_basis': unit,
                       'listings_generated_at': captured}],
            'sales': list(sales.values()), 'listings': listings}
