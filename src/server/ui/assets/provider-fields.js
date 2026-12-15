// Shared verbatim with the local desktop setup window through initialization_script.
// This widget knows field types, not providers or authorization methods.
globalThis.BonsaiProviderFields = (root, schema) => {
  const inputs = new Map();
  root.replaceChildren();
  for (const field of schema.fields) {
    const row = document.createElement('label');
    row.textContent = field.label;
    const input = document.createElement(field.kind === 'select' ? 'select' : 'input');
    input.setAttribute('aria-label', field.label);
    input.required = field.required;
    if (field.kind === 'select') {
      for (const option of field.options) input.append(new Option(option.label, option.id));
    } else {
      // Endpoint normalization accepts bare hosts too; validation lives in Rust.
      input.type = field.kind === 'url' ? 'text' : field.kind;
      if (field.kind === 'url') input.inputMode = 'url';
      input.setAttribute('autocapitalize', 'none');
      input.autocomplete = 'off';
      input.spellcheck = false;
      if (field.min != null) input.min = String(field.min);
      if (field.max != null) input.max = String(field.max);
    }
    input.value = field.value;
    row.append(input);
    root.append(row);
    inputs.set(field.id, input);
  }
  return {
    inputs,
    values: () => Object.fromEntries(schema.fields.map(field => {
      const value = inputs.get(field.id).value;
      return [field.id, field.kind === 'number' ? (value ? Number(value) : null) : value];
    })),
    clearSecrets: values => {
      for (const field of schema.fields) if (field.kind === 'password') {
        inputs.get(field.id).value = '';
        if (values) values[field.id] = '';
      }
    },
  };
};
