// The finished feature around the chosen drawer: packets can be taken from the labels that show.
// drawer/ is the version that was kept: node cli.mjs keep artifacts/notches artifacts/seed-box/drawer notch=80 reach=1.5
import { controls, create as createDrawer } from './drawer/artifact.mjs';

export { controls };
const LABEL_PX = 40;

export function create({ labels, packets = 3 }, values) {
  const drawer = createDrawer({ labels }, values);
  const left = Object.fromEntries(labels.map((label) => [label, packets]));

  return {
    send(event) {
      if (event.type !== 'take') return drawer.send(event);
      const showing = labels.slice(0, Math.floor(drawer.observe().open / LABEL_PX));
      if (showing.includes(event.label) && left[event.label] > 0) left[event.label] -= 1;
    },
    observe: () => ({ ...drawer.observe(), packets: left }),
  };
}
