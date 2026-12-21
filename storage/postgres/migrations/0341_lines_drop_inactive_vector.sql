-- Drop a line's vectors at both widths when it leaves current or contested (lina#1925).
-- Matches lines_drop_changed_vector and messages_forgotten_drop_vector (0157, 0311).
-- Rollback: DROP TRIGGER lines_drop_inactive_vector ON memory.lines;
CREATE TRIGGER lines_drop_inactive_vector AFTER UPDATE OF state ON memory.lines
    FOR EACH ROW
    WHEN (OLD.state IN ('current', 'contested') AND NEW.state NOT IN ('current', 'contested'))
    EXECUTE FUNCTION memory.drop_vector('line');
