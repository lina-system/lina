ALTER TABLE work.person RENAME COLUMN front_agent TO lina_agent;
ALTER TABLE work.person RENAME CONSTRAINT person_front_agent_check TO person_lina_agent_check;
