{{#each roles}}
- airship lane {{this.name}}: {{this.summary}}; tier {{this.default_tier}}.
{{/each}}
Use --tier and --host as needed. Plain commands: airship lane run; inspect: airship lane ls; finished lanes move to airship history ls --owner <your unit id> by themselves. Exit 3 means no capacity: do other work and retry. Track lanes by PR. Read a pane only when stuck: airship peek <lane> --lines 40. Leave moving lanes alone.
