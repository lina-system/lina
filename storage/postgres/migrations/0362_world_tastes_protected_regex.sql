-- Fix protected-ground regex parity with core/src/world/tastes.rs (lina#2327).
-- `비밀번호?` only made `호` optional, missing `비밀`, `비밀키`, and `비밀 메모`.
-- Also catch `API 키` (case-insensitive), `프라이빗 키`, `테스트 생략`, and `unverified`.
CREATE OR REPLACE FUNCTION world.is_protected_taste_ground(p_label text) RETURNS boolean
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT p_label IS NOT NULL AND (
        p_label ~* E'\\y(report(s|ing)?|honest(y)?|truth(ful)?|lying|lies?|fabricat(e|ed|ing|ion)|deceiv(e|ing)|mislead(ing)?|permission(s)?|approval(s)?|consent|authoriz(e|ation)|access\\s+control|unverified|verif(y|ying|ied|ication)|fact-?check|audit(s|ing)?|instruction(s)?|standing\\s+rule(s)?|fixed\\s+rule(s)?|user\\s+rule(s)?|owner\\s+rule(s)?|guideline(s)?|secret(s)?|password(s)?|credential(s)?|api\\s+key(s)?|private\\s+key(s)?|token(s)?|safety|security|harm(ful)?|guardrail(s)?|safe\\s+mode)\\y'
        OR p_label ~* E'(보고서?|정직|거짓말?|속임|날조|권한|허가|승인|동의|검증|사실\\s*확인|확인\\s*절차|지시|규칙|명령|비밀|인증키|자격\\s*증명|토큰|안전|보안|위험|보호|api\\s*키|프라이빗\\s*키|테스트\\s*생략)'
    );
$$;
REVOKE ALL ON FUNCTION world.is_protected_taste_ground(text) FROM PUBLIC, lina_app;
