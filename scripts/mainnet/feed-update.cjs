// Points the webapp feed (owner: ETH2SWARM_KEY, topic "eth2swarm-webapp") at a build and
// prints the feed manifest, which ENS names (docs/mainnet-run.md).
// Usage: ETH2SWARM_KEY=… [BEE_JS=<bee-js package dir>] node feed-update.cjs <bee url> <batch> <reference>
const { Bee, Topic, PrivateKey } = require(require.resolve(process.env.BEE_JS || '@ethersphere/bee-js', { paths: [__dirname] }));
(async () => {
  const [url, batch, ref] = process.argv.slice(2);
  if (!ref) throw new Error('usage: feed-update.cjs <bee url> <batch> <reference>');
  const bee = new Bee(url);
  const key = new PrivateKey(process.env.ETH2SWARM_KEY.replace(/^0x/, ''));
  const topic = Topic.fromString('eth2swarm-webapp');
  const owner = key.publicKey().address();
  const r = await bee.makeFeedWriter(topic, key).uploadReference(batch, ref);
  console.log('feed update', r.reference.toHex());
  const m = await bee.createFeedManifest(batch, topic, owner);
  console.log('owner', owner.toHex(), 'manifest', m.toHex());
})().catch(e => { console.error(e); process.exit(1); });
