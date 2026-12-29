/** The address of the terminal of a container (ADR 0050). */
export function terminalUrl(
  origin: string,
  target: { server: string; engine: string; name: string },
  size: { rows: number; cols: number },
): string {
  const part = encodeURIComponent;
  const url = new URL(
    `/v1/servers/${part(target.server)}/containers/${part(target.engine)}/${part(target.name)}/terminal`,
    origin,
  );
  url.protocol = url.protocol === 'https:' ? 'wss:' : 'ws:';
  url.search = `rows=${size.rows}&cols=${size.cols}`;
  return url.href;
}
