#!/usr/bin/env python3
"""A stand-in for the two hosts of Google that a browser sign-in talks
to: the page where the user accepts, and the address that gives the
sign-in for the code. Every value is fake.

  google.py start    this Mac takes 127.0.0.1 for the two hosts, and
                     trusts an authority made here
  google.py accept   the page of the sign-in that waits accepts
  google.py deny     the page of the sign-in that waits refuses access
  google.py drive    the host of Drive comes here too: it gives the
                     address and a drawn picture of the account, and every
                     other request fails as a Drive that is away for now
  google.py stop     everything as it was

It changes the hosts file and the trust of the system, so it runs in a
Tier VM guest only: `main` ends it anywhere else before it does
anything. The keys stay in a folder of the guest's home and go with
`stop`.
"""
import http.server
import json
import os
import pathlib
import ssl
import struct
import subprocess
import sys
import time
import urllib.parse
import zlib

HOSTS = ("accounts.google.com", "oauth2.googleapis.com")
# Only `drive` sends it here: with it, the daemon talks to a stand-in in
# place of no Drive at all.
DRIVE = "www.googleapis.com"
# The pictures of the accounts. The file is for everybody who has its address.
PICTURES = "lh3.googleusercontent.com"
ACCOUNT = "vapor-vm@example.com"
AUTHORITY = "Vapor VM sign-in test authority"
KEYCHAIN = "/Library/Keychains/System.keychain"
RESULTS = "/Volumes/My Shared Files/results"
FOLDER = pathlib.Path.home() / ".vapor-vm-google"
ACCEPTED = FOLDER / "accepted"
DENIED = FOLDER / "denied"
MARK = "# vapor-vm-google"

# The page asks again on its own address until `accept` or `deny`,
# which take the place of the person who answers.
PAGE = b"""<!doctype html><meta charset="utf-8"><meta http-equiv="refresh" content="1">
<title>Stand-in for Google</title>
<body style="font: 24px -apple-system; margin: 4em">
<p>Stand-in for the page of Google.</p><p>A person accepts here.</p>
"""

CONFIG = f"""[req]
distinguished_name = name
[name]
[authority]
basicConstraints = critical, CA:TRUE
keyUsage = critical, keyCertSign, cRLSign
subjectKeyIdentifier = hash
[host]
basicConstraints = critical, CA:FALSE
keyUsage = critical, digitalSignature
extendedKeyUsage = serverAuth
subjectAltName = {", ".join(f"DNS:{host}" for host in (*HOSTS, DRIVE, PICTURES))}
authorityKeyIdentifier = keyid
"""


def run(*command, check=True):
    return subprocess.run(command, cwd=FOLDER, check=check, capture_output=True, text=True)


def sudo(*command, check=True):
    return run("sudo", "-n", *command, check=check)


class Google(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        address = urllib.parse.urlsplit(self.path)
        if self.host() == PICTURES:
            # The sign-in must not go to a server that has pictures only.
            if self.headers.get("Authorization"):
                self.send_error(403)
            else:
                self.answer("image/png", picture())
            return
        if self.to_drive():
            self.drive(address.path)
            return
        query = dict(urllib.parse.parse_qsl(address.query))
        if address.path != "/o/oauth2/v2/auth":
            self.send_error(404)
        elif answered(ACCEPTED, query):
            self.back(query, code="4/vapor-vm-test")
        elif answered(DENIED, query):
            self.back(query, error="access_denied")
        else:
            self.answer("text/html", PAGE)

    def back(self, query, **answer):
        """Sends the browser back to the sign-in, as Google does."""
        answer = urllib.parse.urlencode({"state": query["state"], **answer})
        self.send_response(302)
        self.send_header("Location", f"{query['redirect_uri']}/?{answer}")
        self.end_headers()

    def do_POST(self):
        self.rfile.read(int(self.headers.get("Content-Length", 0)))
        if self.to_drive():
            self.drive(None)
            return
        sign_in = {
            "access_token": "ya29.test",
            "refresh_token": "1//vapor-vm-test",
            "expires_in": 3599,
        }
        self.answer("application/json", json.dumps(sign_in).encode())

    def do_OTHER(self):
        self.rfile.read(int(self.headers.get("Content-Length", 0)))
        self.drive(None)

    do_PUT = do_PATCH = do_DELETE = do_OTHER

    def host(self):
        return self.headers.get("Host", "").split(":")[0]

    def to_drive(self):
        return self.host() == DRIVE

    def drive(self, path):
        if path == "/drive/v3/about":
            link = f"https://{PICTURES}/a/vapor-vm=s64"
            about = {"user": {"emailAddress": ACCOUNT, "photoLink": link}}
            self.answer("application/json", json.dumps(about).encode())
        else:
            self.send_error(503)

    def answer(self, kind, body):
        self.send_response(200)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def picture():
    """A PNG of 64 by 64 points: a light hill and a sun on a dark green sky."""
    rows = bytearray()
    for y in range(64):
        rows.append(0)
        for x in range(64):
            if (x - 42) ** 2 + (y - 20) ** 2 < 70:
                rows += bytes((255, 206, 92))
            elif y > 40 + (x - 26) ** 2 / 60:
                rows += bytes((214, 232, 196))
            else:
                rows += bytes((22, 92 + y, 88 + y))

    def chunk(kind, data):
        check = zlib.crc32(kind + data)
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", check)

    size = struct.pack(">IIBBBBB", 64, 64, 8, 2, 0, 0, 0)
    parts = (b"IHDR", size), (b"IDAT", zlib.compress(bytes(rows))), (b"IEND", b"")
    return b"\x89PNG\r\n\x1a\n" + b"".join(chunk(*part) for part in parts)


def answered(marker, query):
    """Whether the person answered the page of this sign-in; the answer
    is used once."""
    if marker.exists() and marker.read_text() == query.get("redirect_uri"):
        marker.unlink()
        return True
    return False


def serve():
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(FOLDER / "host.pem", FOLDER / "host.key")
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 443), Google)
    # The handshake runs in the thread of the request: a browser opens
    # connections that send nothing, and one of them in the accept loop
    # would hold every other.
    server.socket = context.wrap_socket(
        server.socket, server_side=True, do_handshake_on_connect=False)
    server.serve_forever()


def start():
    stop()
    FOLDER.mkdir(mode=0o700)
    (FOLDER / "openssl.cnf").write_text(CONFIG)
    for name in ("authority", "host"):
        run("openssl", "ecparam", "-name", "prime256v1", "-genkey", "-noout", "-out", f"{name}.key")
    run("openssl", "req", "-x509", "-new", "-sha256", "-key", "authority.key", "-days", "2",
        "-config", "openssl.cnf", "-extensions", "authority", "-subj", f"/CN={AUTHORITY}",
        "-out", "authority.pem")
    run("openssl", "req", "-new", "-key", "host.key", "-config", "openssl.cnf",
        "-subj", f"/CN={HOSTS[0]}", "-out", "host.csr")
    run("openssl", "x509", "-req", "-sha256", "-in", "host.csr", "-CA", "authority.pem",
        "-CAkey", "authority.key", "-CAcreateserial", "-days", "2",
        "-extfile", "openssl.cnf", "-extensions", "host", "-out", "host.pem")
    sudo("security", "add-trusted-cert", "-d", "-r", "trustRoot", "-k", KEYCHAIN, "authority.pem")
    hosts = pathlib.Path("/etc/hosts").read_text().rstrip("\n")
    write_hosts(f"{hosts}\n127.0.0.1 {' '.join(HOSTS)} {MARK}\n")
    with open(FOLDER / "server.log", "w") as log:
        # Port 443 of one address takes the superuser.
        subprocess.Popen(
            ["sudo", "-n", f"HOME={pathlib.Path.home()}", sys.executable, __file__, "serve"],
            stdin=subprocess.DEVNULL, stdout=log, stderr=log, start_new_session=True)
    address = f"https://{HOSTS[0]}/o/oauth2/v2/auth"
    run("curl", "-fsS", "--retry", "20", "--retry-connrefused", "--retry-delay", "1",
        "--cacert", "authority.pem", "-o", "/dev/null", address)
    # curl takes the hosts file by itself when mDNSResponder has no
    # answer. nscurl has the resolver and the trust of Safari, and ends
    # well whatever it gets.
    page = run("nscurl", address).stdout.encode()
    if PAGE not in page:
        sys.exit(f"google.py: a browser does not get the page: {page[:500]}")


def drive():
    hosts = pathlib.Path("/etc/hosts").read_text().rstrip("\n")
    write_hosts(f"{hosts}\n127.0.0.1 {DRIVE} {PICTURES} {MARK}\n")
    address = f"https://{DRIVE}/drive/v3/about"
    for _ in range(30):
        if ACCOUNT in run("nscurl", address, check=False).stdout:
            return
        time.sleep(1)
    sys.exit(f"google.py: {address} does not give the address of the account")


def accept():
    answer(ACCEPTED)


def deny():
    answer(DENIED)


def answer(marker):
    # Safari opens the pages of its last session again, and their
    # sign-ins are over. A person answers the page of the one that waits.
    waiting = run("pgrep", "-f", "[v]apor auth login").stdout.split()
    listens = run("lsof", "-nP", "-a", "-p", ",".join(waiting), "-iTCP", "-sTCP:LISTEN", "-Fn")
    address = next(line[1:] for line in listens.stdout.splitlines() if line.startswith("n"))
    marker.write_text(f"http://{address}")
    for _ in range(60):
        if not marker.exists():
            return
        time.sleep(0.5)
    log = (FOLDER / "server.log").read_text()[-1000:]
    sys.exit(f"google.py: the browser did not ask for the page again; the log ends with: {log}")


def stop():
    if not FOLDER.exists():
        return
    sudo("pkill", "-f", "[g]oogle.py serve", check=False)
    hosts = pathlib.Path("/etc/hosts").read_text().splitlines(keepends=True)
    write_hosts("".join(line for line in hosts if MARK not in line))
    # The record of its trust stays: macOS asks for a password to remove
    # one. It names a certificate whose key goes away here.
    sudo("security", "delete-certificate", "-c", AUTHORITY, KEYCHAIN, check=False)
    subprocess.run(["rm", "-rf", str(FOLDER)], check=True)


def write_hosts(text):
    (FOLDER / "hosts").write_text(text)
    # Never a copy onto the file: that empties it first, and
    # mDNSResponder, which reads it at each change, can read it empty
    # and miss what comes after.
    sudo("cp", "hosts", "/etc/hosts.new")
    sudo("mv", "/etc/hosts.new", "/etc/hosts")
    sudo("killall", "-HUP", "mDNSResponder")


def main():
    guest = subprocess.run(
        ["/usr/sbin/sysctl", "-n", "kern.hv_vmm_present"], capture_output=True, text=True)
    if guest.stdout.strip() != "1" or not os.path.isdir(RESULTS):
        sys.exit("google.py: not a Tier VM guest; stop")
    steps = {
        "start": start, "accept": accept, "deny": deny, "drive": drive, "stop": stop,
        "serve": serve,
    }
    try:
        steps[sys.argv[1]]()
    except subprocess.CalledProcessError as error:
        sys.exit(f"google.py: {' '.join(error.cmd)}: {error.stderr.strip()}")


if __name__ == "__main__":
    main()
