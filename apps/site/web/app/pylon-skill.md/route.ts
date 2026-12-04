// GET /pylon-skill.md in a repo checkout. The image copies the skill to
// public/pylon-skill.md, and a file under public/ is served before this route,
// so in production this handler never runs.
export { GET } from "../agent/v1/skill/route";
