USE shop;

CREATE TABLE customers (
    id    int PRIMARY KEY,
    name  varchar(100) NOT NULL,
    email varchar(200)
);

CREATE TABLE orders (
    id          int PRIMARY KEY,
    customer_id int NOT NULL,
    total       decimal(10, 2) NOT NULL,
    note        text,
    INDEX orders_customer_idx (customer_id),
    CONSTRAINT orders_customer_fk FOREIGN KEY (customer_id) REFERENCES customers (id)
);

CREATE TABLE notes (
    id   int AUTO_INCREMENT PRIMARY KEY,
    body text
);

CREATE VIEW customer_totals AS
    SELECT c.name, sum(o.total) AS total
    FROM customers c JOIN orders o ON o.customer_id = c.id
    GROUP BY c.name;

INSERT INTO customers VALUES (1, 'Ada', 'ada@example.com'), (2, 'Bob', NULL), (3, 'Cy', '');
INSERT INTO orders VALUES (1, 1, 10.50, NULL), (2, 1, 3.00, 'gift'), (3, 2, 7.25, NULL);
