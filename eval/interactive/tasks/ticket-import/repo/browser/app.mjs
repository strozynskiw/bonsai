import {parse} from './records.mjs';
import {build} from './report.mjs';
import {render} from './view.mjs';

export function preview(format, text) {
  const report = build(parse(format, text));
  return {report, html: render(report)};
}
