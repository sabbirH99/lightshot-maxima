// Toolbar and recording-bar icons (stroke style comes from the global `svg` rule in styles.css).
const Icon = ({ children }: { children: React.ReactNode }) => (
  <svg className="ico" viewBox="0 0 24 24" aria-hidden="true">
    {children}
  </svg>
);

const speaker = <path d="M4 9.5h3.5L12 5.5v13l-4.5-4H4z" />;
const mic = (
  <>
    <rect x="9" y="3" width="6" height="11" rx="3" />
    <path d="M5.5 11a6.5 6.5 0 0 0 13 0M12 17.5V21M8.5 21h7" />
  </>
);
const slash = <path className="slash" d="M3.5 3.5l17 17" />;

export const icons = {
  rect: <Icon><rect x="4" y="6" width="16" height="12" rx="1" /></Icon>,
  arrow: <Icon><path d="M5 19 19 5M9 5h10v10" /></Icon>,
  ellipse: <Icon><ellipse cx="12" cy="12" rx="9" ry="7" /></Icon>,
  pen: <Icon><path d="M4 20l1-4.5L16 4.5a2.1 2.1 0 0 1 3 0l.5.5a2.1 2.1 0 0 1 0 3L8.500 19zM14 6.500l3.500 3.500" /></Icon>,
  lens: <Icon><circle cx="10.5" cy="10.5" r="6.5" /><path d="m15.500 15.500 5 5M10.500 7.500v6M7.500 10.500h6" /></Icon>,
  pin: <Icon><circle cx="12" cy="12" r="8.5" /><path d="M10 9.500 12.500 8v8" /></Icon>,
  undo: <Icon><path d="M9 6 4.500 10.500 9 15M4.500 10.500H14a5.500 5.500 0 0 1 0 11h-2" /></Icon>,
  save: <Icon><path d="M12 4v11M7.500 10.500 12 15l4.500-4.500M5 20h14" /></Icon>,
  close: <Icon><path d="M6 6l12 12M18 6 6 18" /></Icon>,
  record: <Icon><circle className="solid" cx="12" cy="12" r="7" /></Icon>,
  stop: <Icon><rect className="solid" x="6" y="6" width="12" height="12" rx="2" /></Icon>,
  sound: <Icon>{speaker}<path d="M15.500 9a4.500 4.500 0 0 1 0 6M18 6.500a8 8 0 0 1 0 11" /></Icon>,
  soundOff: <Icon>{speaker}{slash}</Icon>,
  mic: <Icon>{mic}</Icon>,
  micOff: <Icon>{mic}{slash}</Icon>,
  check: <Icon><path d="m5 12.500 4.500 4.500L19 7.500" /></Icon>,
  cross: <Icon><path d="m7 7 10 10M17 7 7 17" /></Icon>,
  tag: <Icon><path d="M3.500 11.500v-7a1 1 0 0 1 1-1h7l9 9-8 8z" /><path d="M8 8h.01" /></Icon>,
  pointer: <Icon><path d="M6 3.500 18.500 13h-6l-3 6.500z" /></Icon>,
  trash: <Icon><path d="M4.500 7h15M9.500 7V4.500h5V7M6.500 7l1 12.500h9l1-12.500M10 10.500v5.500M14 10.500v5.500" /></Icon>,
  highlight: <Icon><path d="M8 4H5a1 1 0 0 0-1 1v3M16 4h3a1 1 0 0 1 1 1v3M4 16v3a1 1 0 0 0 1 1h3" /><path d="m12 12 8.500 3.200-3.700 1.600-1.600 3.700z" /></Icon>,
};
