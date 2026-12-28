// The screen of a VM, with its sound and its clipboard. noVNC has no sound, and stays as it is.

import RFB from '../vendor/novnc/core/rfb.js';
import Deflator from '../vendor/novnc/core/deflator.js';

const SOUND = -259;
/** Messages that only QEMU knows, and those about sound among them. */
const QEMU = 255;
const ABOUT_SOUND = 1;
const [ENABLE, DISABLE, FORMAT] = [0, 1, 2];
const [ENDS, BEGINS, SAMPLES] = [0, 1, 2];
const SIGNED_16 = 3;
const RATE = 48000;
const CHANNELS = 2;
/** Seconds that are kept back, so that a late packet is not heard. */
const RESERVE = 0.06;
/** More than this would be too far behind the picture. */
const MOST_BEHIND = 0.4;
/** The server takes no longer text. */
const MOST_TEXT = 1 << 20;

const { messages } = RFB;
const sendEncodings = messages.clientEncodings;
messages.clientEncodings = (sock, encodings) => sendEncodings(sock, [...encodings, SOUND]);

/** Guests with Linux would paste the CR and the NUL that noVNC adds. */
messages.extendedClipboardProvide = (sock, formats, [text]) => {
  const content = new TextEncoder().encode(text);
  const plain = new Uint8Array(4 + content.length);
  new DataView(plain.buffer).setUint32(0, content.length);
  plain.set(content, 4);
  const packed = new Deflator().deflate(plain);
  const data = new Uint8Array(4 + packed.length);
  data.set([0x10, 0, 0, 1]);
  data.set(packed, 4);
  messages.clientCutText(sock, data, true);
};

function tellAboutSound(sock, operation, about = () => {}) {
  sock.sQpush8(QEMU);
  sock.sQpush8(ABOUT_SOUND);
  sock.sQpush16(operation);
  about();
  sock.flush();
}

class Speaker {
  #context = new AudioContext({ sampleRate: RATE, latencyHint: 'interactive' });
  #next = 0;

  play(bytes) {
    const now = this.#context.currentTime;
    const count = Math.floor(bytes.length / (2 * CHANNELS));
    if (!count || this.#context.state !== 'running' || this.#next > now + MOST_BEHIND) return;
    if (this.#next <= now) this.#next = now + RESERVE;
    const samples = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    const buffer = this.#context.createBuffer(CHANNELS, count, RATE);
    for (let channel = 0; channel < CHANNELS; channel += 1) {
      const target = buffer.getChannelData(channel);
      for (let at = 0; at < count; at += 1) target[at] = samples.getInt16((at * CHANNELS + channel) * 2, true) / 32768;
    }
    const source = this.#context.createBufferSource();
    source.buffer = buffer;
    source.connect(this.#context.destination);
    source.start(this.#next);
    this.#next += count / RATE;
  }

  /** Browsers only allow sound after a click. */
  wake() {
    this.#context.resume().catch(() => {});
  }

  close() {
    this.#context.close().catch(() => {});
  }
}

export class Screen extends RFB {
  #speaker = null;
  #offersSound = false;

  /** Turns the sound on or off, now or as soon as there is some. */
  set sound(isOn) {
    if (isOn === Boolean(this.#speaker)) {
      this.#speaker?.wake();
      return;
    }
    this.#speaker?.close();
    this.#speaker = isOn ? new Speaker() : null;
    this.#speaker?.wake();
    this.#listen();
  }

  #listen() {
    if (!this.#offersSound || this._rfbConnectionState !== 'connected') return;
    if (this.#speaker) {
      tellAboutSound(this._sock, FORMAT, () => {
        this._sock.sQpush8(SIGNED_16);
        this._sock.sQpush8(CHANNELS);
        this._sock.sQpush32(RATE);
      });
    }
    tellAboutSound(this._sock, this.#speaker ? ENABLE : DISABLE);
  }

  /** Gives the text to the guest, which asks for it when someone pastes. */
  copy(text) {
    this.clipboardPasteFrom(text.slice(0, MOST_TEXT).replaceAll('\r\n', '\n'));
  }

  disconnect() {
    this.sound = false;
    super.disconnect();
  }

  _handleRect() {
    if (this._FBU.encoding !== SOUND) return super._handleRect();
    this.#offersSound = true;
    if (this.#speaker) this.#listen();
    return true;
  }

  _normalMsg() {
    if (this._FBU.rects > 0 || this._sock.rQpeek8() !== QEMU) return super._normalMsg();
    if (this._sock.rQwait('sound', 4)) return false;
    const [, about, , operation] = this._sock.rQpeekBytes(4);
    if (about !== ABOUT_SOUND || ![ENDS, BEGINS, SAMPLES].includes(operation)) return this._fail('Unknown message of QEMU');
    if (operation !== SAMPLES) {
      this._sock.rQskipBytes(4);
      return true;
    }
    if (this._sock.rQwait('sound', 8)) return false;
    const size = new DataView(this._sock.rQpeekBytes(8).buffer).getUint32(4);
    if (this._sock.rQwait('sound', 8 + size)) return false;
    this._sock.rQskipBytes(8);
    this.#speaker?.play(this._sock.rQshiftBytes(size));
    return true;
  }
}
