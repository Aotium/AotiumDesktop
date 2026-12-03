# Research harnesses (not product code)

`bake/`, `launch/` and `measure/` are the Java demos behind
`docs/画饼（TODO）/`. They are deliberately outside the Cargo workspace and the
CI build: they are run by hand with a JDK 28 and a game installation, and they
are not shipped with the launcher.

They also predate the current product: the bake demo still writes a baked
classpath, and the launch demo still describes the Celeritas client patch that
the launcher no longer applies. Treat them as experiment records, not as a
specification of the product. If they are no longer needed, delete this
directory as a whole rather than porting it.
