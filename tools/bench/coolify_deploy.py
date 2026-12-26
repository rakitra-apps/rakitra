#!/usr/bin/env python3
"""Deploys the benchmark's two sites on a fresh Coolify (roadmap 10.8), run in
its VM: the API is switched on with a token of the first account, then site.lab
and app.lab become one compose service, from the images lab/site:1 and
lab/app:1."""

import base64
import json
import subprocess
import urllib.error
import urllib.request

PHP = """
$s = instanceSettings(); $s->is_api_enabled = true; $s->save();
$u = App\\Models\\User::first(); $t = $u->teams()->first();
session(['currentTeam' => $t]);
echo 'OUT '.$u->createToken('lab', ['root'])->plainTextToken.' '
    .App\\Models\\Server::findOrFail(0)->uuid.PHP_EOL;
"""
out = subprocess.run(["docker", "exec", "coolify", "php", "artisan", "tinker", "--execute", PHP],
                     check=True, capture_output=True, text=True).stdout
token, server = next(l for l in out.splitlines() if l.startswith("OUT ")).split()[1:]


def call(path, payload):
    req = urllib.request.Request("http://127.0.0.1:8000/api/v1/" + path, json.dumps(payload).encode(),
                                 {"content-type": "application/json", "accept": "application/json",
                                  "authorization": "Bearer " + token})
    try:
        return json.load(urllib.request.urlopen(req, timeout=300))
    except urllib.error.HTTPError as e:
        print(path, e.code, e.read()[:900])
        raise SystemExit(1)


project = call("projects", {"name": "demo"})["uuid"]
compose = """services:
  site:
    image: lab/site:1
    pull_policy: never
    restart: always
  web:
    image: lab/app:1
    pull_policy: never
    restart: always
"""
service = call("services", {
    "name": "demo", "server_uuid": server, "project_uuid": project,
    "environment_name": "production", "instant_deploy": True,
    "docker_compose_raw": base64.b64encode(compose.encode()).decode(),
    "urls": [{"name": "site", "url": "http://site.lab"},
             {"name": "web", "url": "http://app.lab:8080"}],
})
print("deploy queued", service["uuid"])
