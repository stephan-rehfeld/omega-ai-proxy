#!/usr/bin/env python3
"""Kleiner SMTP-Server zum Testen des Mailversands: nimmt jede Mail an und legt sie als
<Nummer>.eml im Verzeichnis ab. Mit einer Datei "fail" im Verzeichnis antwortet er auf MAIL FROM
mit 451 (vorübergehender Fehler), um Wiederholungen zu testen.

Mit --cert/--key bietet er STARTTLS an; der Proxy prüft Zertifikate, mit einem selbstsignierten
scheitert also der Handshake, was den Fehlerpfad testet.

    python3 -I tools/fake_smtp.py --port 2525 --dir run/mails [--cert c.pem --key k.pem]
"""

import argparse
import os
import socket
import ssl
import sys
import threading


def serve(sock, args, ctx):
    f = sock.makefile("rwb")

    def say(line):
        f.write(line.encode() + b"\r\n")
        f.flush()

    say("220 fake-smtp")
    mail_from, rcpt = None, []
    while True:
        line = f.readline()
        if not line:
            return
        cmd = line.decode(errors="replace").strip()
        verb = cmd.split(" ", 1)[0].upper()
        if verb in ("EHLO", "HELO"):
            ext = ["250-fake-smtp", "250-8BITMIME"]
            if ctx:
                ext.append("250-STARTTLS")
            ext.append("250 AUTH PLAIN LOGIN")
            for e in ext:
                say(e)
        elif verb == "STARTTLS" and ctx:
            say("220 go ahead")
            try:
                sock = ctx.wrap_socket(sock, server_side=True)
            except (ssl.SSLError, OSError):
                return
            f = sock.makefile("rwb")
        elif verb == "AUTH":
            say("235 ok")
        elif verb == "MAIL":
            if os.path.exists(os.path.join(args.dir, "fail")):
                say("451 try again later")
                continue
            mail_from, rcpt = cmd, []
            say("250 ok")
        elif verb == "RCPT":
            rcpt.append(cmd)
            say("250 ok")
        elif verb == "DATA":
            say("354 end with .")
            lines = []
            while True:
                data = f.readline()
                if data in (b".\r\n", b".\n", b""):
                    break
                lines.append(data[1:] if data.startswith(b"..") else data)
            n = len([x for x in os.listdir(args.dir) if x.endswith(".eml")]) + 1
            with open(os.path.join(args.dir, f"{n:04}.eml"), "wb") as out:
                out.write(b"".join(lines))
            say("250 queued")
        elif verb == "RSET":
            mail_from, rcpt = None, []
            say("250 ok")
        elif verb == "NOOP":
            say("250 ok")
        elif verb == "QUIT":
            say("221 bye")
            return
        else:
            say("502 not implemented")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--port", type=int, required=True)
    parser.add_argument("--dir", required=True)
    parser.add_argument("--cert")
    parser.add_argument("--key")
    args = parser.parse_args()
    os.makedirs(args.dir, exist_ok=True)
    ctx = None
    if args.cert:
        ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        ctx.load_cert_chain(args.cert, args.key)
    srv = socket.create_server(("127.0.0.1", args.port))
    print(f"SMTP auf {args.port}", flush=True)
    while True:
        sock, _ = srv.accept()

        def run(sock=sock):
            try:
                serve(sock, args, ctx)
            except (OSError, ssl.SSLError):
                pass
            finally:
                sock.close()
        threading.Thread(target=run, daemon=True).start()


if __name__ == "__main__":
    sys.exit(main())
