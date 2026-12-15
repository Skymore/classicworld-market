"""One receive-only source, independent bounded queues for scanner consumers."""
import queue
import threading
import sys
from pathlib import Path

NATIVE_ONLY = bool(getattr(sys, 'frozen', False) and Path(__file__).with_name('native-only').is_file())
BACKENDS = ('native',) if NATIVE_ONLY else ('windows', 'native', 'windivert')


class CaptureFeed:
    def __init__(self):
        self._lock = threading.Lock()
        self._ready = threading.Event()
        self._stopped = threading.Event()
        self._listeners = ()

    def start(self):
        self._ready.set()

    def subscribe(self):
        if not self._ready.wait(8) or self._stopped.is_set():
            raise OSError('Capture source unavailable')
        packets = queue.Queue(maxsize=8192)
        overflow = threading.Event()
        with self._lock:
            self._listeners += ((packets, overflow),)

        def close():
            with self._lock:
                self._listeners = tuple(row for row in self._listeners if row[0] is not packets)

        return packets, overflow, self._stopped, close

    def publish(self, packet):
        # Immutable game_transport.tcp_packet tuple, no other processes' data.
        # Subscribers may stop independently. Never block the capture thread.
        for packets, overflow in self._listeners:
            try:
                packets.put_nowait(packet)
            except queue.Full:
                overflow.set()

    def stop(self):
        self._stopped.set()
        self._ready.set()
