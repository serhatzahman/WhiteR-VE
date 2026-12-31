// Passkeys: a fingerprint, a face, or a security key instead of a password.

import { ApiError, call } from './api.js';

const WAIT = 120000;

const encoded = (buffer) => btoa(String.fromCharCode(...new Uint8Array(buffer))).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
const decoded = (text) => Uint8Array.from(atob(text.replace(/-/g, '+').replace(/_/g, '/')), (one) => one.charCodeAt(0));

/** Browsers only offer passkeys on pages that have a name and a certificate they trust. */
export const offered = () => Boolean(window.PublicKeyCredential) && window.isSecureContext && location.protocol === 'https:' && !/^\d+(\.\d+){3}$|^\[/.test(location.hostname);

/** Somebody who closes the question of the browser has not made a mistake. */
export const isGivenUp = (error) => error?.name === 'NotAllowedError' || error?.name === 'AbortError';

/** Returns what a login returns. */
export async function logIn() {
  const { challenge, host } = await call('POST', ['auth', 'passkey', 'options']);
  const made = await navigator.credentials.get({ publicKey: { challenge: decoded(challenge), rpId: host, userVerification: 'required', timeout: WAIT } });
  const { response } = made;
  const body = { id: encoded(made.rawId), client_data: encoded(response.clientDataJSON), authenticator_data: encoded(response.authenticatorData), signature: encoded(response.signature) };
  return call('POST', ['auth', 'passkey'], { body });
}

/** Makes a passkey on this device, or on one it can reach, for the account that is logged in. */
export async function add(name, password) {
  const options = await call('POST', ['auth', 'passkeys', 'options'], { body: { password } });
  const made = await navigator.credentials.create({
    publicKey: {
      challenge: decoded(options.challenge),
      rp: { id: options.host, name: 'WhiteR VE' },
      user: { id: decoded(options.user_id), name: options.username, displayName: options.username },
      pubKeyCredParams: options.algorithms.map((alg) => ({ type: 'public-key', alg })),
      excludeCredentials: options.exclude.map((id) => ({ type: 'public-key', id: decoded(id) })),
      authenticatorSelection: { residentKey: 'required', requireResidentKey: true, userVerification: 'required' },
      attestation: 'none',
      timeout: WAIT,
    },
  });
  const { response } = made;
  const key = response.getPublicKey?.();
  if (!key) throw new ApiError(0, 'passkey_unsupported', '');
  const body = { name, client_data: encoded(response.clientDataJSON), authenticator_data: encoded(response.getAuthenticatorData()), public_key: encoded(key), algorithm: response.getPublicKeyAlgorithm() };
  return call('POST', ['auth', 'passkeys'], { body });
}
