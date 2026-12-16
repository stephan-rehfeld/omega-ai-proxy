#!/usr/bin/env python3
"""Kleiner LDAP-Server zum Testen von Anmeldung, Suche und Abgleich ohne echtes Verzeichnis.

Kann, was der Proxy braucht: Simple Bind, Suche (Filter mit &, |, !, =, Präfix* und =*), Größengrenze
(Ergebnis 4), Unbind, StartTLS und LDAPS (mit --cert/--key). Das Verzeichnis steht in einer
JSON-Datei, die bei jeder Anfrage neu gelesen wird; so kann ein Test Personen entfernen oder
Fehler einschalten:

    {"service": {"dn": "cn=svc,dc=test", "password": "geheim"},
     "people": [{"uid": "anna", "cn": "Anna Muster", "mail": "anna@example.org", "password": "pw"}],
     "fail": "search"}       # optional: "search" oder "bind" antworten mit Ergebnis 51 (busy)

Der DN einer Person ist uid=<uid>,ou=people,dc=test.

    python3 -I tools/fake_ldap.py --port 3389 --data run/ldap.json [--tls-port 6636 --cert c.pem --key k.pem]
"""

import argparse
import json
import socket
import ssl
import sys
import threading

BASE = "dc=test"
STARTTLS = "1.3.6.1.4.1.1466.20037"


# ---------- BER ----------

def read_tlv(data, i):
    """(Tag, Wert, nächster Index)"""
    tag = data[i]
    n = data[i + 1]
    i += 2
    if n & 0x80:
        k = n & 0x7F
        n = int.from_bytes(data[i:i + k], "big")
        i += k
    return tag, data[i:i + n], i + n


def children(data):
    i, out = 0, []
    while i < len(data):
        tag, value, i = read_tlv(data, i)
        out.append((tag, value))
    return out


def length(n):
    if n < 0x80:
        return bytes([n])
    b = n.to_bytes((n.bit_length() + 7) // 8, "big")
    return bytes([0x80 | len(b)]) + b


def tlv(tag, value):
    return bytes([tag]) + length(len(value)) + value


def integer(n, tag=0x02):
    return tlv(tag, n.to_bytes(max(1, (n.bit_length() + 8) // 8), "big", signed=True))


def octets(s, tag=0x04):
    return tlv(tag, s.encode() if isinstance(s, str) else s)


def seq(*parts, tag=0x30):
    return tlv(tag, b"".join(parts))


def message(msg_id, op):
    return seq(integer(msg_id), op)


def result(tag, code, text=""):
    return seq(integer(code, 0x0A), octets(""), octets(text), tag=tag)


# ---------- Verzeichnis ----------

def load(path):
    with open(path) as f:
        return json.load(f)


def entries(data):
    for p in data.get("people", []):
        attrs = {k: v for k, v in p.items() if k != "password"}
        attrs.setdefault("objectClass", "person")
        yield f"uid={p['uid']},ou=people,{BASE}", attrs, p.get("password")


def get(attrs, name):
    for k, v in attrs.items():
        if k.lower() == name.lower():
            return v if isinstance(v, list) else [v]
    return []


def matches(f, attrs):
    tag, value = f
    if tag == 0xA0:  # and
        return all(matches(c, attrs) for c in children(value))
    if tag == 0xA1:  # or
        return any(matches(c, attrs) for c in children(value))
    if tag == 0xA2:  # not
        return not matches(children(value)[0], attrs)
    if tag == 0xA3:  # equalityMatch
        (_, a), (_, v) = children(value)
        return v.decode().lower() in [x.lower() for x in get(attrs, a.decode())]
    if tag == 0xA4:  # substrings
        (_, a), (_, subs) = children(value)
        values = [x.lower() for x in get(attrs, a.decode())]
        for stag, s in children(subs):
            s = s.decode().lower()
            if stag == 0x80:
                values = [x for x in values if x.startswith(s)]
            elif stag == 0x81:
                values = [x for x in values if s in x]
            else:
                values = [x for x in values if x.endswith(s)]
        return bool(values)
    if tag == 0x87:  # present
        return bool(get(attrs, value.decode()))
    return False


# ---------- Verbindung ----------

class Conn:
    def __init__(self, sock, data_path, tls_ctx):
        self.sock, self.data_path, self.tls_ctx = sock, data_path, tls_ctx
        self.buf = b""

    def read_message(self):
        while True:
            if len(self.buf) >= 2:
                try:
                    tag, value, end = read_tlv(self.buf, 0)
                    if end <= len(self.buf):
                        self.buf = self.buf[end:]
                        return value
                except IndexError:
                    pass
            chunk = self.sock.recv(65536)
            if not chunk:
                return None
            self.buf += chunk

    def send(self, data):
        self.sock.sendall(data)

    def serve(self):
        while True:
            body = self.read_message()
            if body is None:
                return
            parts = children(body)
            msg_id = int.from_bytes(parts[0][1], "big")
            tag, op = parts[1]
            data = load(self.data_path)
            if tag == 0x60:
                self.bind(msg_id, op, data)
            elif tag == 0x63:
                self.search(msg_id, op, data)
            elif tag == 0x42:  # unbind
                return
            elif tag == 0x77:
                name = children(op)[0][1].decode()
                if name == STARTTLS and self.tls_ctx:
                    self.send(message(msg_id, seq(integer(0, 0x0A), octets(""), octets(""),
                                                  octets(STARTTLS, 0x8A), tag=0x78)))
                    self.sock = self.tls_ctx.wrap_socket(self.sock, server_side=True)
                    self.buf = b""
                else:
                    self.send(message(msg_id, result(0x78, 2, "unsupported")))
            else:
                self.send(message(msg_id, result(0x78, 2, "unsupported")))

    def bind(self, msg_id, op, data):
        parts = children(op)
        dn = parts[1][1].decode()
        password = parts[2][1].decode()
        if data.get("fail") == "bind":
            code = 51
        elif not dn and not password:
            code = 0  # anonym
        else:
            known = {e[0]: e[2] for e in entries(data)}
            svc = data.get("service")
            if svc:
                known[svc["dn"]] = svc["password"]
            code = 0 if dn in known and known[dn] == password and password else 49
        self.send(message(msg_id, result(0x61, code)))

    def search(self, msg_id, op, data):
        parts = children(op)
        size_limit = int.from_bytes(parts[3][1], "big")
        filt = parts[6]
        wanted = [v.decode() for _, v in children(parts[7][1])]
        if data.get("fail") == "search":
            self.send(message(msg_id, result(0x65, 51, "busy")))
            return
        found = [(dn, attrs) for dn, attrs, _ in entries(data) if matches(filt, attrs)]
        code = 0
        if size_limit and len(found) > size_limit:
            found, code = found[:size_limit], 4
        for dn, attrs in found:
            names = wanted or list(attrs)
            values = b"".join(
                seq(octets(a), tlv(0x31, b"".join(octets(v) for v in get(attrs, a))))
                for a in names if get(attrs, a))
            self.send(message(msg_id, seq(octets(dn), seq(values), tag=0x64)))
        self.send(message(msg_id, result(0x65, code)))


def listen(port, data_path, tls_ctx, wrap):
    srv = socket.create_server(("127.0.0.1", port), reuse_port=False)
    while True:
        sock, _ = srv.accept()

        def run(sock=sock):
            try:
                if wrap:
                    sock = tls_ctx.wrap_socket(sock, server_side=True)
                Conn(sock, data_path, tls_ctx).serve()
            except (OSError, ssl.SSLError, IndexError):
                pass
            finally:
                sock.close()
        threading.Thread(target=run, daemon=True).start()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--port", type=int, required=True)
    parser.add_argument("--tls-port", type=int, help="LDAPS")
    parser.add_argument("--data", required=True)
    parser.add_argument("--cert")
    parser.add_argument("--key")
    args = parser.parse_args()
    ctx = None
    if args.cert:
        ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        ctx.load_cert_chain(args.cert, args.key)
    if args.tls_port:
        threading.Thread(target=listen, args=(args.tls_port, args.data, ctx, True), daemon=True).start()
    print(f"LDAP auf {args.port}" + (f", LDAPS auf {args.tls_port}" if args.tls_port else ""), flush=True)
    listen(args.port, args.data, ctx, False)


if __name__ == "__main__":
    sys.exit(main())
