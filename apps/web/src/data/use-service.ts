import { useEffect, useState } from "preact/hooks";
import type { ServiceResult } from "../../../client/src/api/unbuilt";

export function useService<T>(read: () => Promise<ServiceResult<T>>, revision = 0) {
  const [response, setResponse] = useState<{ read: typeof read; result: ServiceResult<T> }>();
  useEffect(() => {
    let active = true;
    void read().then(result => { if (active) setResponse({ read, result }); });
    return () => { active = false; };
  }, [read, revision]);
  return response?.read === read ? response.result : undefined;
}
