// Beş servis ayrı süreçtir: biri çökerse diğerleri çalışmaya devam eder.
const service = (name) => ({
  name: `muzik-${name}`,
  script: `./bin/${name}`,
  cwd: __dirname,
  interpreter: 'none',
  // yt-dlp ve deno da bin/ içinde durur.
  env: { PATH: `${__dirname}/bin:${process.env.PATH}` },
  // Token yanlışsa sonsuza dek yeniden başlamasın.
  min_uptime: '20s',
  max_restarts: 10,
  exp_backoff_restart_delay: 1000,
});
module.exports = { apps: ['resolver', 'player', 'bot', 'announcer', 'painter'].map(service) };
