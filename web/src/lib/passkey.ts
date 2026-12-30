/**
 * The browser's side of passkeys (ADR 0060). The server sends `WebAuthn`
 * options as JSON and takes the credential back as JSON, so the browser does
 * the conversion itself.
 */
import type { components } from './api/schema';

/** Whether this browser can use passkeys here: it needs a secure context. */
export function passkeysSupported(): boolean {
  return typeof globalThis.PublicKeyCredential?.parseRequestOptionsFromJSON === 'function';
}

/** A credential as the API's schema has it: an object it does not look into. */
type Wire = components['schemas']['PasskeyAssertion']['credential'];
type Options = components['schemas']['PasskeyChallenge']['options'];

/** Registers a new credential. `null` when the user or the browser stopped it. */
export async function createPasskey(options: Options): Promise<Wire | null> {
  return ceremony(() =>
    navigator.credentials.create({
      publicKey: PublicKeyCredential.parseCreationOptionsFromJSON(
        (options as { publicKey?: unknown }).publicKey as PublicKeyCredentialCreationOptionsJSON,
      ),
    }),
  );
}

/** Signs a challenge with a passkey. `null` when it was stopped. */
export async function usePasskey(options: Options): Promise<Wire | null> {
  return ceremony(() =>
    navigator.credentials.get({
      publicKey: PublicKeyCredential.parseRequestOptionsFromJSON(
        (options as { publicKey?: unknown }).publicKey as PublicKeyCredentialRequestOptionsJSON,
      ),
    }),
  );
}

async function ceremony(ask: () => Promise<Credential | null>): Promise<Wire | null> {
  try {
    const credential = (await ask()) as PublicKeyCredential | null;
    return credential ? (credential.toJSON() as unknown as Wire) : null;
  } catch {
    return null;
  }
}
