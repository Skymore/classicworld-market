"""Directional frame decoders and gap recovery. No transport, storage or UI."""
import struct
from classicworld_codec import AES_KEY, advance, aes_payload, frame_header
from probe_session_crypto import shuffle
from game_transport import LIMIT, cw_transport, decode_server


class Decoder:
    client = False

    def __init__(self, observe):
        self.buf = bytearray()
        self.iv = self.civ = None
        self.observe = observe
        self.frames = 0

    def feed(self, data):
        self.buf.extend(data)
        if len(self.buf) > LIMIT:
            raise ValueError('Client frame buffer limit' if self.client else 'Frame buffer limit')
        if self.iv is None:
            if len(self.buf) < 21:
                return
            if self.buf[:11].hex() != '1300010001000000010030':
                raise ValueError('Unsupported greeting')
            self.civ = bytes(self.buf[11:15])
            self.iv = bytes(self.buf[15:19])
            del self.buf[:21]
        while len(self.buf) >= 4:
            left, right = struct.unpack_from('<HH', self.buf)
            length = left ^ right
            if cw_transport:
                # For an incomplete frame validate just its header. Recopying the
                # full partial body for each arriving segment would be quadratic.
                size = 4 + length if len(self.buf) >= 4 + length else 4
                frame = bytes(self.buf) if len(self.buf) == size else bytes(self.buf[:size])
                result = cw_transport.read_frame(frame, self.iv,
                                                 shuffle, AES_KEY if self.client else None)
                if result is None:
                    return
                plain, self.iv = result
            else:
                if length < 2 or self.buf[:4] != frame_header(length, self.iv, self.client):
                    raise ValueError('Client frame/IV mismatch' if self.client else 'Frame/IV mismatch; reconnect required')
                if len(self.buf) < 4 + length:
                    return
                wire = bytes(self.buf[4:4+length])
                if self.client:
                    plain = aes_payload(wire, self.iv)
                    self.iv = advance(self.iv)
                else:
                    plain, self.iv = decode_server(wire, self.iv, shuffle, advance)
            del self.buf[:4+length]
            self.frames += 1
            self.observe(plain)

    def resync(self, missing, data):
        return resync(self, missing, data, self.client)


class ClientDecoder(Decoder):
    # Outgoing messages already have an IV from the server greeting.
    client = True

    def __init__(self, iv, observe):
        super().__init__(observe)
        if len(iv) != 4:
            raise ValueError('Invalid client IV')
        self.iv = iv


def resync(decoder,missing,data,client,frames=64):
    """Continue after `missing` bytes the capture never saw, then `data`.

    A lost segment used to leave the connection undecodable until the next
    channel change. The cipher only needs the right IV, and the IV advances
    once per frame: if the gap ends inside the frame in progress, that frame
    is dropped and decoding resumes exactly after it; otherwise try 0..63
    lost frames and take the earliest place where a frame header and the
    next one both match their IVs (a false match is about 1 in 4 billion).
    Returns the frames lost, or None when no alignment is certain."""
    if decoder.iv is None:return None
    iv,start,dropped=decoder.iv,None,0
    if len(decoder.buf)>=4:
        dropped=1
        a,b=struct.unpack('<HH',bytes(decoder.buf[:4]));owed=4+(a^b)-len(decoder.buf)
        iv=advance(iv)
        if missing<owed:start=owed-missing      # the gap ended inside this frame
    if cw_transport:
        best = cw_transport.alignment(bytes(data), iv, shuffle, client, frames, start)
        if best is None:
            return None
        at, lost, decoder.iv = best
        decoder.buf = bytearray(data[at:])
        decoder.feed(b'')
        return dropped + lost
    def header_ok(at,key):
        if at+4>len(data):return False
        a,b=struct.unpack_from('<HH',data,at);length=a^b
        return length>=2 and data[at:at+4]==frame_header(length,key,client)
    def confirmed(at,key):
        if not header_ok(at,key):return False
        a,b=struct.unpack_from('<HH',data,at);following=at+4+(a^b)
        return header_ok(following,advance(key))
    best=None
    key=iv
    for lost in range(frames if start is None else 1):
        marker=frame_header(0,key,client)[:2]
        at=data.find(marker,0 if start is None else start)
        while at!=-1 and (best is None or at<best[0]):
            if (start is None or at==start) and confirmed(at,key):
                best=(at,lost,key);break
            if start is not None:break
            at=data.find(marker,at+1)
        key=advance(key)
    if best is None:return None
    at,lost,key=best
    decoder.buf=bytearray(data[at:]);decoder.iv=key
    decoder.feed(b'')
    return dropped+lost
