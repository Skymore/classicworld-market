"""Offsets after the counted skill-point books in a full character snapshot."""
import struct


def character_shift(data):
    if len(data)<242 or data[14:24]!=bytes.fromhex('00000000000100000000'):
        raise ValueError('Unsupported character envelope')
    count=data[229]
    if count>20 or len(data)<242+5*count:
        raise ValueError('Invalid skill-point book count')
    books=set()
    for pos in range(230,230+5*count,5):
        book,points=struct.unpack_from('<BI',data,pos)
        if book in books or book>19 or points>65535:
            raise ValueError('Invalid skill-point book')
        books.add(book)
    return 5*(count-1)
