/** What the command palette offers. */
export interface Command {
  id: string;
  label: string;
  run: () => void;
}

/** The commands whose label holds every word of `query`, in their order. */
export function matching(commands: Command[], query: string): Command[] {
  const words = query.toLowerCase().split(/\s+/).filter(Boolean);
  return commands.filter((command) => {
    const label = command.label.toLowerCase();
    return words.every((word) => label.includes(word));
  });
}
