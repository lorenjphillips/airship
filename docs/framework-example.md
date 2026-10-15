# A custom framework

[The quickfix example](../airship/data/examples/quickfix/framework.json) defines one lane that
makes a failing command pass. Its [runner](../airship/data/examples/quickfix/bin/fix.py) calls
`airship exec --key agent`, commits only staged changes and writes a result. The keyed agent step
resumes after a move or restart; repeated commits are skipped when the tree is clean.

```sh
airship framework validate ./airship/data/examples/quickfix --deep
airship framework use ./airship/data/examples/quickfix
airship framework settings check 'make test'
airship lane fix 'login test times out'
```

To customize the shipped pipeline one block at a time:

```sh
airship framework new mine --extends default --block brief.pipeline --block roles.build
airship framework use mine
```

Edit the copied files under `$AIRSHIP_HOME/frameworks/mine/`. Inherited runners continue to resolve
inside the framework that declared them. `framework eject` copies the resolved policy into a
standalone directory; `framework use none` keeps core sessions, decisions, refresh and moves.
