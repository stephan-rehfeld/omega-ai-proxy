"""Software-Passkey für die Tests: erzeugt die Antworten, die ein Browser mit einem Authenticator
auf die Optionen des Proxys schicken würde (WebAuthn, ES256, Attestation "none").

Ohne Abhängigkeiten: P-256 und ECDSA sind hier in reinem Python gerechnet, CBOR nur so weit, wie
die Attestation es braucht. Zum Testen, nicht zum Schützen von irgendetwas.

    key = SoftPasskey("http://localhost:8000")
    credential = key.create(options)       # Antwort auf /me/passkeys/start
    assertion = key.get(options)           # Antwort auf /login/passkey/start
"""

import base64
import hashlib
import json
import os
import secrets

# ---------- P-256 ----------

P = 0xFFFFFFFF00000001000000000000000000000000FFFFFFFFFFFFFFFFFFFFFFFF
A = P - 3
N = 0xFFFFFFFF00000000FFFFFFFFFFFFFFFFBCE6FAADA7179E84F3B9CAC2FC632551
G = (0x6B17D1F2E12C4247F8BCE6E563A440F277037D812DEB33A0F4A13945D898C296,
     0x4FE342E2FE1A7F9B8EE7EB4A7C0F9E162BCE33576B315ECECBB6406837BF51F5)


def _add(p, q):
    if p is None:
        return q
    if q is None:
        return p
    if p[0] == q[0] and (p[1] + q[1]) % P == 0:
        return None
    if p == q:
        lam = (3 * p[0] * p[0] + A) * pow(2 * p[1], -1, P) % P
    else:
        lam = (q[1] - p[1]) * pow(q[0] - p[0], -1, P) % P
    x = (lam * lam - p[0] - q[0]) % P
    return x, (lam * (p[0] - x) - p[1]) % P


def _mul(k, point):
    result = None
    while k:
        if k & 1:
            result = _add(result, point)
        point = _add(point, point)
        k >>= 1
    return result


def _der_int(n):
    b = n.to_bytes((n.bit_length() + 8) // 8, "big")
    return b"\x02" + bytes([len(b)]) + b


def sign(private, message):
    """ECDSA mit SHA-256, Signatur DER-kodiert wie bei WebAuthn"""
    z = int.from_bytes(hashlib.sha256(message).digest(), "big")
    while True:
        k = secrets.randbelow(N - 1) + 1
        r = _mul(k, G)[0] % N
        s = pow(k, -1, N) * (z + r * private) % N
        if r and s:
            body = _der_int(r) + _der_int(s)
            return b"\x30" + bytes([len(body)]) + body


# ---------- CBOR (nur was die Attestation braucht) ----------

def _head(major, n):
    if n < 24:
        return bytes([major << 5 | n])
    if n < 256:
        return bytes([major << 5 | 24, n])
    return bytes([major << 5 | 25]) + n.to_bytes(2, "big")


def cbor(v):
    if isinstance(v, int):
        return _head(0, v) if v >= 0 else _head(1, -1 - v)
    if isinstance(v, bytes):
        return _head(2, len(v)) + v
    if isinstance(v, str):
        return _head(3, len(v.encode())) + v.encode()
    if isinstance(v, dict):
        return _head(5, len(v)) + b"".join(cbor(k) + cbor(x) for k, x in v.items())
    raise TypeError(type(v))


def b64u(data):
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode()


def unb64u(text):
    return base64.urlsafe_b64decode(text + "=" * (-len(text) % 4))


class SoftPasskey:
    def __init__(self, origin):
        self.origin = origin
        self.private = secrets.randbelow(N - 1) + 1
        self.public = _mul(self.private, G)
        self.cred_id = os.urandom(16)
        self.user_handle = None
        self.counter = 0

    def _client_data(self, kind, challenge):
        return json.dumps({"type": kind, "challenge": challenge, "origin": self.origin,
                           "crossOrigin": False}).encode()

    def create(self, options):
        """Antwort auf die Optionen von /me/passkeys/start"""
        p = options["publicKey"]
        self.user_handle = unb64u(p["user"]["id"])
        cose = cbor({1: 2, 3: -7, -1: 1, -2: self.public[0].to_bytes(32, "big"),
                     -3: self.public[1].to_bytes(32, "big")})
        auth_data = (hashlib.sha256(p["rp"]["id"].encode()).digest() + bytes([0x45])
                     + (0).to_bytes(4, "big") + bytes(16) + len(self.cred_id).to_bytes(2, "big")
                     + self.cred_id + cose)
        attestation = cbor({"fmt": "none", "attStmt": {}, "authData": auth_data})
        return {"id": b64u(self.cred_id), "rawId": b64u(self.cred_id), "type": "public-key",
                "response": {"attestationObject": b64u(attestation),
                             "clientDataJSON": b64u(self._client_data("webauthn.create", p["challenge"]))},
                "extensions": {}}

    def get(self, options, tamper=False):
        """Antwort auf die Optionen von /login/passkey/start oder /me/confirm/passkey"""
        p = options["publicKey"]
        self.counter += 1
        auth_data = (hashlib.sha256(p["rpId"].encode()).digest() + bytes([0x05])
                     + self.counter.to_bytes(4, "big"))
        client_data = self._client_data("webauthn.get", p["challenge"])
        signature = sign(self.private, auth_data + hashlib.sha256(client_data).digest())
        if tamper:
            auth_data = auth_data[:-1] + bytes([auth_data[-1] ^ 1])
        return {"id": b64u(self.cred_id), "rawId": b64u(self.cred_id), "type": "public-key",
                "response": {"authenticatorData": b64u(auth_data), "clientDataJSON": b64u(client_data),
                             "signature": b64u(signature), "userHandle": b64u(self.user_handle)},
                "extensions": {}}
