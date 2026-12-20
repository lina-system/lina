export function containsText(text: string): (name: string) => boolean {
  return (name) => name.includes(text);
}
