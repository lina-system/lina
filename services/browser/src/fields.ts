// Which form fields hold something a screenshot must not show: passwords, one-time codes, payment cards and bank
// accounts, told by type, `autocomplete` and what the page calls the field.

/** What the page says about one field, and what the field holds. */
export interface Field {
  type: string;
  autocomplete: string;
  /** Its labels, placeholder and names, its own and those of the custom element it is inside. */
  hints: string[];
  value: string;
  /** What a select shows for its value. */
  shown: string;
}

/** Reads the field it is called on. Runs in the page. */
export function readField(this: Element): Field {
  const el = this as HTMLInputElement & HTMLSelectElement;
  const root = el.getRootNode() as ShadowRoot;
  const named = [el, ...(root.host ? [root.host] : [])];
  const labelledBy = (el.getAttribute("aria-labelledby") ?? "").split(/\s+/).map((id) => root.getElementById(id));
  return {
    type: String(el.type ?? ""),
    autocomplete: named.map((e) => e.getAttribute("autocomplete") ?? "").join(" "),
    hints: [
      ...named.flatMap((e) => ["aria-label", "label", "placeholder", "title", "name", "id"].map((name) => e.getAttribute(name) ?? "")),
      ...[...Array.from(el.labels ?? []), ...labelledBy].map((label) => label?.textContent ?? ""),
    ],
    value: String(el.value ?? el.textContent ?? ""),
    shown: Array.from(el.selectedOptions ?? [], (option) => option.label).join(" "),
  };
}

/** Input types nobody types a value into. */
const NOT_TYPED = new Set(["hidden", "checkbox", "radio", "button", "submit", "reset", "file", "image", "range", "color"]);

const NAMED_SENSITIVE = [
  /pass ?(word|code|phrase)|passwd|pwd|\bpin(code)?\b|비밀 ?번호|비번|암호/,
  /one ?time|\bt?otp(code|field|input)?\b|\b[2m]fa\b|(verification|authentication|security|auth|sms) ?code|인증 ?(번호|코드)|보안 ?코드|일회용/,
  /card ?(number|num\b|no\b|#|expir)|(credit|debit) ?card|\bcc ?(number|num|no|exp|csc|cvc|cvv)|\b(cvc|cvv|csc)(code)?\b|^card( part)? \d+$|카드 ?번호/,
  /(account|acct) ?(number|num\b|no\b|#)|\b(account|acct)( id)?[ \d:*]*$|\biban\b|routing ?(number|no\b)|sort ?code|계좌/,
];

export function isSensitive(field: Field): boolean {
  if (field.type === "password") return true;
  if (NOT_TYPED.has(field.type)) return false;
  if (field.autocomplete.toLowerCase().split(/\s+/).some((token) => token.startsWith("cc-") || /^(current-password|new-password|one-time-code)$/.test(token))) return true;
  return field.hints.some((hint) => {
    // `cardNumber`, `card_number`, `Card number` and `cardNumber1` are one name.
    const words = hint.replace(/([a-z])([A-Z])|([A-Z])(?=[A-Z][a-z])|([A-Za-z])(?=\d)/g, "$1$3$4 $2").replace(/[\s_.[\]-]+/g, " ").trim().toLowerCase();
    // An abbreviation in capitals can run into the next word (`OTPinput`), so the name also counts as it is written.
    return NAMED_SENSITIVE.some((pattern) => pattern.test(words) || pattern.test(hint.toLowerCase()));
  });
}
