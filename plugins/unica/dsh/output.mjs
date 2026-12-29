/** DSH's native chat renders MCP content blocks. Unica returns successful
 * queries in structuredContent so programmatic callers can use the JSON. */
export function withUnicaRenderer(output) {
  return {
    ...output,
    render(args, value) {
      if (value.content.length === 0 && value.structuredContent !== undefined) {
        return [{ type: 'text', text: JSON.stringify(value.structuredContent) }];
      }
      return output.render(args, value);
    },
  };
}
