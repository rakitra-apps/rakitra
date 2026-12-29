# Connections between apps

By default an app can reach the internet and, if it is native, the port of any other app on the server. A container app cannot reach the server's loopback at all. Connections say which app may reach which, and strict mode closes everything else.

Connections work between apps on the same server.

## Declare a connection

```sh
rakitra app connect web database --to postgres
rakitra app connect web cache --address 127.0.0.1:6379
rakitra app connections web
```

`web` receives the address to use in `RAKITRA_CONNECT_DATABASE` and `RAKITRA_CONNECT_CACHE` at its next deployment. A connection name has 1 to 32 characters, and an app has at most 16 connections.

An address must be on the server's loopback or a private IPv4 network, outside ports 20000 to 30999. Adding one asks for your password again.

## Turn on strict mode

```sh
rakitra app strict web on
```

A strict app reaches the internet, DNS and its connections, and nothing else of the server. It does not start if its rules cannot be put in place. Turning strict mode off asks for your password again.

Strict mode is off by default. Turn it on for the apps that face the internet first: if one of them is taken over, the attacker cannot reach your other apps.

## Remove a connection

```sh
rakitra app disconnect web cache
```

The services of one Compose app share a network and are not limited from each other.
