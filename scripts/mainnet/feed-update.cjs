// Points the webapp feed (owner = the mainnet key, topic "eth2swarm-webapp") at a build.
// Usage: ETH2SWARM_KEY=… node update.cjs <batch> <reference>; prints the feed manifest.
const { Bee, Topic, PrivateKey } = require('/home/biafra/tools/bee-factory-patched/node_modules/@ethersphere/bee-js');
(async () => {
  const [batch, ref] = process.argv.slice(2);
  const bee = new Bee('http://127.0.0.1:1633');
  const key = new PrivateKey(process.env.ETH2SWARM_KEY.replace(/^0x/, ''));
  const topic = Topic.fromString('eth2swarm-webapp');
  const owner = key.publicKey().address();
  const w = bee.makeFeedWriter(topic, key);
  const r = await w.uploadReference(batch, ref);
  console.log('feed update', r.reference.toHex());
  const m = await bee.createFeedManifest(batch, topic, owner);
  console.log('owner', owner.toHex(), 'manifest', m.toHex());
})().catch(e => { console.error(e); process.exit(1); });
