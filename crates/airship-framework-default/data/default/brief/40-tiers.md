Role defaults {{role_tiers}}. Use --tier to override. Options are tried in order on the target host. Pin a listed choice with --model and, when needed, --provider. Runtimes without a login check need an explicit --model or --runtime.
{{#each tiers}}
- {{this.name}}: {{this.use}}{{#if this.effort}} · effort {{this.effort}}{{/if}}{{#if this.options}} · options {{this.options}}{{else}}{{#if this.model}} · model {{this.model}}{{/if}}{{/if}}
{{/each}}
Escalate one tier when work stalls or is harder than advertised. Model choice never settles a product question.
