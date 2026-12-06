import asyncio
import os
import sys

import asyncpg
from dotenv import load_dotenv

from queries import rolling_average_sentiment


async def main() -> None:
    load_dotenv()
    database_url = os.getenv("DATABASE_URL")
    if not database_url:
        raise RuntimeError("DATABASE_URL not set")

    user_id = sys.argv[1] if len(sys.argv) > 1 else os.getenv("USER_ID", "user_123")

    conn = await asyncpg.connect(database_url)
    try:
        rows = await rolling_average_sentiment(conn, user_id)
        for row in rows:
            print(row)
    finally:
        await conn.close()


if __name__ == "__main__":
    asyncio.run(main())
