#!/usr/bin/env python3
"""Deploys the benchmark's two sites on a fresh Dokploy (roadmap 10.8), run in
its VM: an account signs up, then site.lab and app.lab become one compose
service each, from the images lab/site:1 and lab/app:1."""

import http.cookiejar
import json
import secrets
import urllib.error
import urllib.request

jar = http.cookiejar.CookieJar()
op = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(jar))
origin = "http://127.0.0.1:3000"
signup = {"email": "lab@rival.lab", "password": secrets.token_urlsafe(18) + "Aa1!",
          "name": "lab", "lastName": "lab"}
op.open(urllib.request.Request(origin + "/api/auth/sign-up/email", json.dumps(signup).encode(),
        {"content-type": "application/json", "origin": origin}), timeout=120).read()
base = origin + "/api/trpc/"
def call(name, payload):
    req = urllib.request.Request(base + name, json.dumps({"json": payload}).encode(),
        {"content-type": "application/json", "origin": "http://127.0.0.1:3000"})
    try:
        return json.load(op.open(req, timeout=120))["result"]["data"]["json"]
    except urllib.error.HTTPError as e:
        print(name, e.code, e.read()[:600]); raise SystemExit(1)
project = call("project.create", {"name": "demo", "description": ""})
env = project.get("environment", {}).get("environmentId") or project.get("environmentId")
print("project keys", sorted(project), "env", env)
compose = """services:
  site:
    image: lab/site:1
    restart: always
    networks: [dokploy-network]
  web:
    image: lab/app:1
    restart: always
    networks: [dokploy-network]
networks:
  dokploy-network:
    external: true
"""
c = call("compose.create", {"name": "demo", "environmentId": env, "composeType": "docker-compose"})
cid = c["composeId"]
call("compose.update", {"composeId": cid, "sourceType": "raw", "composeFile": compose, "composePath": "./docker-compose.yml"})
for host, svc, port in (("site.lab", "site", 80), ("app.lab", "web", 8080)):
    call("domain.create", {"host": host, "composeId": cid, "serviceName": svc, "port": port, "https": False, "domainType": "compose", "certificateType": "none", "path": "/"})
call("compose.deploy", {"composeId": cid})
print("deploy queued", cid)
